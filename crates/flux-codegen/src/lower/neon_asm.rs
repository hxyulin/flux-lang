//! NEON instructions in `asm!` that keel's IR expresses.
//!
//! flux's `core::arch` writes an intrinsic as the instruction it stands for.
//! To keel, assembly is opaque: it folds no constant in it, and a function
//! that contains any cannot use the argument registers for its values. A
//! template whose instructions only compute vectors from vectors becomes the
//! operations they perform, which keel selects the same instructions for.
//!
//! keel computes in whole registers. An instruction on the low half of its
//! registers works on all of them here, and its result's high half, which
//! the instruction clears, is never read.

use keel_ir::{
    FloatCC, Intrinsic, NeonIntrinsic as N, UnaryOp, VectorBinaryOp as V, VectorReduceOp,
    VectorType,
};

use super::*;

const BYTES: Type = Type::Vector(VectorType::I8x16);
const HALVES: Type = Type::Vector(VectorType::I64x2);
/// A vector of 8 bytes is a number to keel, which keeps it in a vector
/// register, and computes only in whole ones.
const HALF: Type = Type::F64;

/// The type in which a vector of `size` bytes is loaded, kept and stored.
pub(super) fn packed(size: u64) -> Type {
    match size {
        8 => HALF,
        16 => BYTES,
        _ => unreachable!("validated vector width"),
    }
}

/// The part of a register that an instruction names.
#[derive(Clone, Copy, PartialEq)]
enum View {
    /// `{0:v}.4s`
    Whole(VectorType),
    /// `{0:v}.2s`, with the shape that a whole register has.
    Low(VectorType),
    /// `{0:v}.s[1]`
    Lane(VectorType, u8),
    /// `{0:s}`, with its size in bytes.
    Scalar(u32),
    /// `{0:w}`
    General,
}

#[derive(Clone, Copy)]
struct Argument {
    operand: usize,
    view: View,
}

struct Instruction<'a> {
    name: &'a str,
    arguments: SmallVec<[Argument; 6]>,
    immediate: Option<i64>,
}

/// How an operation reads a register.
#[derive(Clone, Copy)]
enum Read {
    Whole,
    /// The low half. The other half may be anything.
    Low,
    /// The high half, as the low half of a register.
    High,
    /// The low half in both halves, or with zeros above.
    Twice,
    Zeroed,
    /// One lane in all lanes.
    Lane(VectorType, u8),
    /// An integer in all lanes.
    General(VectorType),
}

/// What an operation's result leaves in the register it writes.
#[derive(Clone, Copy, PartialEq)]
enum Write {
    Whole,
    Low,
    /// The result's low half above the register's own.
    High,
    /// The first lane, of this many bytes.
    Scalar(u32),
    /// The lane with this number, over the register's own.
    Lane(u8),
}

#[derive(Clone, Copy)]
enum Action {
    Move,
    Binary(V),
    /// Adds neighbours in the first operand, then in the second.
    Pairwise(V),
    Unary(UnaryOp),
    /// All ones in the lanes where the comparison holds.
    Compare(IntCC),
    CompareFloats(FloatCC),
    /// All ones in the lanes where the operands share a bit.
    Test,
    /// Adds the product of the last two operands to the first, or subtracts it.
    MultiplyAdd(V),
    /// As `MultiplyAdd`, rounded once.
    FusedMultiplyAdd,
    /// `a & !b`.
    Clear,
    /// `a | !b`.
    OrNot,
    /// The bits of the second operand where the first has ones, else of the third.
    Select,
    Shift(V),
    /// The bytes from this one on of both operands together.
    Extract,
    /// For each lane of as many, which lane of the operands it is.
    Lanes(fn(u8, u8) -> u8),
    /// As `Lanes`, of the instruction that picks every other lane of both.
    Unzip(u8),
    /// As `Lanes`, the second half of both operands' lanes in turn.
    ZipHigh,
    Neon(N),
    Widen {
        signed: bool,
    },
    Convert(ConvertOp),
    Reduce(VectorReduceOp),
    Intrinsic(Intrinsic),
}

struct Step {
    action: Action,
    /// The shape of the result in a whole register.
    shape: VectorType,
    reads: SmallVec<[(usize, Read); 6]>,
    immediate: Option<i64>,
    write: Write,
    to: usize,
}

/// What a template's operations compute, if there are operations that do.
pub(super) struct Plan {
    steps: SmallVec<[Step; 2]>,
    outputs: SmallVec<[usize; 2]>,
}

/// A template's text with the operands in it.
struct Reader<'a, F> {
    pieces: std::slice::Iter<'a, flux_hir::AsmTemplatePiece>,
    text: &'a str,
    registers: &'a [flux_hir::AsmRegister],
    constant: F,
}

impl<'a, F: FnMut(usize) -> Option<i64>> Reader<'a, F> {
    fn fill(&mut self) {
        while self.text.is_empty()
            && let Some(flux_hir::AsmTemplatePiece::Text(text)) = self.pieces.as_slice().first()
        {
            self.pieces.next();
            self.text = text.as_str();
        }
    }

    fn eat(&mut self, text: &str) -> bool {
        self.fill();
        match self.text.strip_prefix(text) {
            Some(rest) => {
                self.text = rest;
                true
            }
            None => false,
        }
    }

    fn word(&mut self) -> &'a str {
        self.fill();
        let end = self
            .text
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(self.text.len());
        let (word, rest) = self.text.split_at(end);
        self.text = rest;
        word
    }

    fn operand(&mut self) -> Option<(usize, Option<char>)> {
        self.fill();
        if !self.text.is_empty() {
            return None;
        }
        match self.pieces.next()? {
            flux_hir::AsmTemplatePiece::Operand { index, modifier } => {
                Some((*index as usize, *modifier))
            }
            flux_hir::AsmTemplatePiece::Text(_) => None,
        }
    }

    fn number(&mut self) -> Option<i64> {
        self.fill();
        if self.text.is_empty() {
            return match self.operand()? {
                (index, None) if self.registers[index] == flux_hir::AsmRegister::Const => {
                    (self.constant)(index)
                }
                _ => None,
            };
        }
        let value = self.word().parse().ok()?;
        // The zero that a floating-point comparison is with.
        (!self.eat(".") || value == 0 && self.word() == "0").then_some(value)
    }

    fn register(&mut self) -> Option<Argument> {
        self.fill();
        let operand = if self.text.is_empty() {
            let (operand, modifier) = self.operand()?;
            let size = match modifier? {
                'w' | 'x' => {
                    let view = View::General;
                    return Some(Argument { operand, view });
                }
                'v' => None,
                'q' => Some(16),
                'd' => Some(8),
                's' => Some(4),
                'h' => Some(2),
                'b' => Some(1),
                _ => return None,
            };
            if let Some(size) = size {
                let view = View::Scalar(size);
                return Some(Argument { operand, view });
            }
            operand
        } else {
            let name = self.word();
            self.registers
                .iter()
                .position(|r| r.fixed().is_some_and(|fixed| fixed.as_str() == name))?
        };
        if !self.eat(".") {
            return None;
        }
        use VectorType::{I8x16, I16x8, I32x4, I64x2};
        let view = match self.word() {
            "16b" => View::Whole(I8x16),
            "8h" => View::Whole(I16x8),
            "4s" => View::Whole(I32x4),
            "2d" => View::Whole(I64x2),
            "8b" => View::Low(I8x16),
            "4h" => View::Low(I16x8),
            "2s" => View::Low(I32x4),
            lane => {
                let shape = match lane {
                    "b" => I8x16,
                    "h" => I16x8,
                    "s" => I32x4,
                    "d" => I64x2,
                    _ => return None,
                };
                let lane = self.eat("[").then(|| self.number())??;
                let lane = u8::try_from(lane).ok().filter(|&i| i < shape.lanes())?;
                self.eat("]").then_some(View::Lane(shape, lane))?
            }
        };
        Some(Argument { operand, view })
    }

    /// `None` is for what is not understood, `Some(None)` for the end.
    fn instruction(&mut self) -> Option<Option<Instruction<'a>>> {
        while self.eat("\n") || self.eat(" ") {}
        let name = self.word();
        if name.is_empty() {
            let end = self.text.is_empty() && self.pieces.as_slice().is_empty();
            return end.then_some(None);
        }
        if !self.eat(" ") {
            return None;
        }
        let mut arguments = SmallVec::new();
        let mut immediate = None;
        loop {
            if self.eat("#") {
                immediate = Some(self.number()?);
                break;
            }
            if self.eat("{") {
                loop {
                    arguments.push(self.register()?);
                    if !self.eat(", ") {
                        break;
                    }
                }
                if !self.eat("}") {
                    return None;
                }
            } else {
                arguments.push(self.register()?);
            }
            if !self.eat(", ") {
                break;
            }
        }
        self.fill();
        let end = self.text.is_empty() && self.pieces.as_slice().is_empty();
        (end || self.eat("\n")).then_some(Some(Instruction {
            name,
            arguments,
            immediate,
        }))
    }
}

/// The lanes that an instruction has a form for, by their size.
const B: u32 = 1;
const H: u32 = 2;
const S: u32 = 4;
const D: u32 = 8;

/// What an instruction does on lanes of one shape, from how many operands
/// beside an immediate, and whether the first of them is the register it
/// writes.
fn lanewise(name: &str, immediate: bool, inputs: usize) -> Option<(Action, usize, bool, u32)> {
    use Action::*;
    let all = B | H | S | D;
    let bhs = B | H | S;
    Some(match name {
        "mov" => (Move, 1, false, B),
        "add" => (Binary(V::Iadd), 2, false, all),
        "sub" => (Binary(V::Isub), 2, false, all),
        "mul" => (Binary(V::Imul), 2, false, bhs),
        "and" => (Binary(V::And), 2, false, B),
        "orr" => (Binary(V::Or), 2, false, B),
        "eor" => (Binary(V::Xor), 2, false, B),
        "bic" => (Clear, 2, false, B),
        "orn" => (OrNot, 2, false, B),
        "mvn" | "not" => (Unary(UnaryOp::Bnot), 1, false, B),
        "bsl" => (Select, 3, true, B),
        "smin" => (Binary(V::Smin), 2, false, bhs),
        "smax" => (Binary(V::Smax), 2, false, bhs),
        "umin" => (Binary(V::Umin), 2, false, bhs),
        "umax" => (Binary(V::Umax), 2, false, bhs),
        "sabd" => (Binary(V::Sabd), 2, false, bhs),
        "uabd" => (Binary(V::Uabd), 2, false, bhs),
        "shadd" => (Binary(V::Shadd), 2, false, bhs),
        "uhadd" => (Binary(V::Uhadd), 2, false, bhs),
        "srhadd" => (Binary(V::Srhadd), 2, false, bhs),
        "urhadd" => (Binary(V::Urhadd), 2, false, bhs),
        "shsub" => (Binary(V::Shsub), 2, false, bhs),
        "uhsub" => (Binary(V::Uhsub), 2, false, bhs),
        "sqadd" => (Neon(N::Sqadd), 2, false, all),
        "uqadd" => (Neon(N::Uqadd), 2, false, all),
        "sqsub" => (Neon(N::Sqsub), 2, false, all),
        "uqsub" => (Neon(N::Uqsub), 2, false, all),
        "addp" => (Pairwise(V::Padd), 2, false, all),
        "sminp" => (Pairwise(V::Psmin), 2, false, bhs),
        "smaxp" => (Pairwise(V::Psmax), 2, false, bhs),
        "uminp" => (Pairwise(V::Pumin), 2, false, bhs),
        "umaxp" => (Pairwise(V::Pumax), 2, false, bhs),
        "cmeq" => (Compare(IntCC::Eq), 2, false, all),
        "cmgt" => (Compare(IntCC::Sgt), 2, false, all),
        "cmge" => (Compare(IntCC::Sge), 2, false, all),
        "cmhi" => (Compare(IntCC::Ugt), 2, false, all),
        "cmhs" => (Compare(IntCC::Uge), 2, false, all),
        "cmlt" if immediate => (Compare(IntCC::Slt), 2, false, all),
        "cmle" if immediate => (Compare(IntCC::Sle), 2, false, all),
        "cmtst" => (Test, 2, false, all),
        "mla" => (MultiplyAdd(V::Iadd), 3, true, bhs),
        "mls" => (MultiplyAdd(V::Isub), 3, true, bhs),
        "saba" => (Neon(N::Saba), 3, true, bhs),
        "uaba" => (Neon(N::Uaba), 3, true, bhs),
        "neg" => (Unary(UnaryOp::Ineg), 1, false, all),
        "clz" => (Unary(UnaryOp::Clz), 1, false, bhs),
        "cnt" => (Unary(UnaryOp::Popcnt), 1, false, B),
        "cls" => (Neon(N::Cls), 1, false, bhs),
        "rbit" => (Neon(N::Rbit), 1, false, B),
        "sqabs" => (Neon(N::Sqabs), 1, false, all),
        "sqneg" => (Neon(N::Sqneg), 1, false, all),
        "shl" => (Shift(V::Shl), 1, false, all),
        "ushr" => (Shift(V::Ushr), 1, false, all),
        "sshr" => (Shift(V::Sshr), 1, false, all),
        "srshr" => (Neon(N::SrshrImm), 1, false, all),
        "urshr" => (Neon(N::UrshrImm), 1, false, all),
        "sri" => (Neon(N::Sri), 2, true, all),
        "sli" => (Neon(N::Sli), 2, true, all),
        "ssra" => (Neon(N::Ssra), 2, true, all),
        "usra" => (Neon(N::Usra), 2, true, all),
        "srsra" => (Neon(N::Srsra), 2, true, all),
        "ursra" => (Neon(N::Ursra), 2, true, all),
        "sshl" => (Neon(N::Sshl), 2, false, all),
        "ushl" => (Neon(N::Ushl), 2, false, all),
        "srshl" => (Neon(N::Srshl), 2, false, all),
        "urshl" => (Neon(N::Urshl), 2, false, all),
        "sqshl" if immediate => (Neon(N::SqshlImm), 1, false, all),
        "uqshl" if immediate => (Neon(N::UqshlImm), 1, false, all),
        "sqshl" => (Neon(N::Sqshl), 2, false, all),
        "uqshl" => (Neon(N::Uqshl), 2, false, all),
        "sqrshl" => (Neon(N::Sqrshl), 2, false, all),
        "uqrshl" => (Neon(N::Uqrshl), 2, false, all),
        "sqshlu" => (Neon(N::Sqshlu), 1, false, all),
        "sqdmulh" => (Neon(N::Sqdmulh), 2, false, H | S),
        "sqrdmulh" => (Neon(N::Sqrdmulh), 2, false, H | S),
        "pmul" => (Neon(N::Pmul), 2, false, B),
        "ext" => (Extract, 2, false, B),
        "rev16" => (Lanes(|i, n| i ^ (n / 8 - 1)), 1, false, B),
        "rev32" => (Lanes(|i, n| i ^ (n / 4 - 1)), 1, false, B | H),
        "rev64" => (Lanes(|i, n| i ^ (n / 2 - 1)), 1, false, bhs),
        "uzp1" => (Unzip(0), 2, false, all),
        "uzp2" => (Unzip(1), 2, false, all),
        "zip1" => (Lanes(|i, n| i / 2 + i % 2 * n), 2, false, all),
        "zip2" => (ZipHigh, 2, false, all),
        "trn1" => (Lanes(|i, n| i / 2 * 2 + i % 2 * n), 2, false, all),
        "trn2" => (Lanes(|i, n| i / 2 * 2 + 1 + i % 2 * n), 2, false, all),
        "fadd" => (Binary(V::Fadd), 2, false, S | D),
        "fsub" => (Binary(V::Fsub), 2, false, S | D),
        "fmul" => (Binary(V::Fmul), 2, false, S | D),
        "fdiv" => (Binary(V::Fdiv), 2, false, S | D),
        "fmin" => (Binary(V::Fmin), 2, false, S | D),
        "fmax" => (Binary(V::Fmax), 2, false, S | D),
        "faddp" => (Pairwise(V::Fpadd), 2, false, S | D),
        "fminp" => (Pairwise(V::Fpmin), 2, false, S | D),
        "fmaxp" => (Pairwise(V::Fpmax), 2, false, S | D),
        "fneg" => (Unary(UnaryOp::Fneg), 1, false, S | D),
        "fabs" => (Unary(UnaryOp::Fabs), 1, false, S | D),
        "fsqrt" => (Unary(UnaryOp::Fsqrt), 1, false, S | D),
        "frintn" => (Unary(UnaryOp::Fnearest), 1, false, S | D),
        "frintp" => (Unary(UnaryOp::Fceil), 1, false, S | D),
        "frintm" => (Unary(UnaryOp::Ffloor), 1, false, S | D),
        "frintz" => (Unary(UnaryOp::Ftrunc), 1, false, S | D),
        "frinta" => (Neon(N::Frinta), 1, false, S | D),
        "fminnm" => (Neon(N::Fminnm), 2, false, S | D),
        "fmaxnm" => (Neon(N::Fmaxnm), 2, false, S | D),
        "fmulx" => (Neon(N::Fmulx), 2, false, S | D),
        "fabd" => (Neon(N::Fabd), 2, false, S | D),
        "frecpe" => (Neon(N::Frecpe), 1, false, S | D),
        "frsqrte" => (Neon(N::Frsqrte), 1, false, S | D),
        "frecps" => (Neon(N::Frecps), 2, false, S | D),
        "frsqrts" => (Neon(N::Frsqrts), 2, false, S | D),
        "fmla" => (FusedMultiplyAdd, 3, true, S | D),
        "fmls" => (Neon(N::Fmls), 3, true, S | D),
        "fcmeq" => (CompareFloats(FloatCC::Eq), 2, false, S | D),
        "fcmgt" => (CompareFloats(FloatCC::Gt), 2, false, S | D),
        "fcmge" => (CompareFloats(FloatCC::Ge), 2, false, S | D),
        "fcmlt" if immediate => (CompareFloats(FloatCC::Lt), 2, false, S | D),
        "fcmle" if immediate => (CompareFloats(FloatCC::Le), 2, false, S | D),
        "facgt" => (Neon(N::Facgt), 2, false, S | D),
        "facge" => (Neon(N::Facge), 2, false, S | D),
        "scvtf" if immediate => (Neon(N::ScvtfFixed), 1, false, S | D),
        "ucvtf" if immediate => (Neon(N::UcvtfFixed), 1, false, S | D),
        "fcvtzs" if immediate => (Neon(N::FcvtzsFixed), 1, false, S | D),
        "fcvtzu" if immediate => (Neon(N::FcvtzuFixed), 1, false, S | D),
        "scvtf" => (Neon(N::Scvtf), 1, false, S | D),
        "ucvtf" => (Neon(N::Ucvtf), 1, false, S | D),
        "fcvtzs" => (Neon(N::Fcvtzs), 1, false, S | D),
        "fcvtzu" => (Neon(N::Fcvtzu), 1, false, S | D),
        "fcvtns" => (Neon(N::Fcvtns), 1, false, S | D),
        "fcvtnu" => (Neon(N::Fcvtnu), 1, false, S | D),
        "fcvtas" => (Neon(N::Fcvtas), 1, false, S | D),
        "fcvtau" => (Neon(N::Fcvtau), 1, false, S | D),
        "fcvtms" => (Neon(N::Fcvtms), 1, false, S | D),
        "fcvtmu" => (Neon(N::Fcvtmu), 1, false, S | D),
        "fcvtps" => (Neon(N::Fcvtps), 1, false, S | D),
        "fcvtpu" => (Neon(N::Fcvtpu), 1, false, S | D),
        "tbl" if inputs == 2 => (Neon(N::Tbl1), 2, false, B),
        _ => return None,
    })
}

/// Whether the second factor can be one lane of a register.
fn multiplies(name: &str) -> bool {
    matches!(
        name,
        "mul" | "mla" | "mls" | "sqdmulh" | "sqrdmulh" | "fmul" | "fmulx" | "fmla" | "fmls"
    )
}

/// An operation with lanes of twice the width of its operands' in its result,
/// on their low halves, or their high halves where the name ends in `2`.
fn widening(name: &str) -> Option<(Action, usize, bool)> {
    use Action::Neon;
    Some(match name {
        "saddl" => (Neon(N::Saddl), 2, false),
        "uaddl" => (Neon(N::Uaddl), 2, false),
        "ssubl" => (Neon(N::Ssubl), 2, false),
        "usubl" => (Neon(N::Usubl), 2, false),
        "smull" => (Neon(N::Smull), 2, false),
        "umull" => (Neon(N::Umull), 2, false),
        "sabdl" => (Neon(N::Sabdl), 2, false),
        "uabdl" => (Neon(N::Uabdl), 2, false),
        "sqdmull" => (Neon(N::Sqdmull), 2, false),
        "smlal" => (Neon(N::Smlal), 3, true),
        "umlal" => (Neon(N::Umlal), 3, true),
        "smlsl" => (Neon(N::Smlsl), 3, true),
        "umlsl" => (Neon(N::Umlsl), 3, true),
        "sabal" => (Neon(N::Sabal), 3, true),
        "uabal" => (Neon(N::Uabal), 3, true),
        "sqdmlal" => (Neon(N::Sqdmlal), 3, true),
        "sqdmlsl" => (Neon(N::Sqdmlsl), 3, true),
        // The first operand is as wide as the result.
        "saddw" => (Neon(N::Saddw), 2, false),
        "uaddw" => (Neon(N::Uaddw), 2, false),
        "ssubw" => (Neon(N::Ssubw), 2, false),
        "usubw" => (Neon(N::Usubw), 2, false),
        "sshll" => (Action::Widen { signed: true }, 1, false),
        "ushll" => (Action::Widen { signed: false }, 1, false),
        "fcvtl" => (Neon(N::Fcvtl), 1, false),
        _ => return None,
    })
}

/// An operation with lanes of half the width of its operands' in its result,
/// which fill the low half, or the high half where the name ends in `2`.
fn narrowing(name: &str) -> Option<(Action, usize)> {
    use Action::Neon;
    Some(match name {
        "xtn" => (Action::Convert(ConvertOp::NarrowLow), 1),
        "sqxtn" => (Neon(N::Sqxtn), 1),
        "uqxtn" => (Neon(N::Uqxtn), 1),
        "sqxtun" => (Neon(N::Sqxtun), 1),
        "addhn" => (Neon(N::Addhn), 2),
        "raddhn" => (Neon(N::Raddhn), 2),
        "subhn" => (Neon(N::Subhn), 2),
        "rsubhn" => (Neon(N::Rsubhn), 2),
        "shrn" => (Neon(N::Shrn), 1),
        "rshrn" => (Neon(N::Rshrn), 1),
        "sqshrn" => (Neon(N::Sqshrn), 1),
        "uqshrn" => (Neon(N::Uqshrn), 1),
        "sqrshrn" => (Neon(N::Sqrshrn), 1),
        "uqrshrn" => (Neon(N::Uqrshrn), 1),
        "sqshrun" => (Neon(N::Sqshrun), 1),
        "sqrshrun" => (Neon(N::Sqrshrun), 1),
        "fcvtn" => (Neon(N::Fcvtn), 1),
        _ => return None,
    })
}

/// The lanes of `shape` as floating-point numbers.
fn floats(shape: VectorType) -> VectorType {
    let lane = match shape.lane_type() {
        Type::I64 | Type::F64 => Type::F64,
        _ => Type::F32,
    };
    VectorType::for_lane(lane, 16).expect("a 16-byte shape")
}

/// The byte swaps of wider lanes that reorder the lanes of `shape` as `order`
/// does. keel turns only a shuffle that `rev64` does into one instruction, and
/// any other into one insertion for each lane; `rev16` and `rev32` swap bytes.
fn byte_swaps(shape: VectorType, order: &[u8]) -> Option<&'static [VectorType]> {
    let size = lane_bytes(shape) as usize;
    let bytes = |j: usize| usize::from(order[j / size]) * size + j % size;
    let swaps = |mask: usize| (0..shape.bytes() as usize).all(|j| bytes(j) == j ^ mask);
    if swaps(1) {
        Some(&[VectorType::I16x8])
    } else if swaps(3) {
        Some(&[VectorType::I32x4])
    } else if swaps(2) {
        // Halves of 32-bit lanes: their four bytes reversed, then each pair.
        Some(&[VectorType::I32x4, VectorType::I16x8])
    } else {
        None
    }
}

fn lane_bytes(shape: VectorType) -> u32 {
    shape.lane_type().bytes().expect("a sized lane")
}

/// The shape of `bytes` bytes to each lane.
fn lanes_of(bytes: u32) -> Option<VectorType> {
    VectorType::for_integer_lane(bytes, 16)
}

fn step(instruction: &Instruction<'_>) -> Option<Step> {
    let name = instruction.name;
    let arguments = &instruction.arguments[..];
    let immediate = instruction.immediate;
    let (to, inputs) = arguments.split_first()?;
    let finish = |action, shape, reads, write| {
        let step = Step {
            action,
            shape,
            reads,
            immediate,
            write,
            to: to.operand,
        };
        step.is_valid().then_some(step)
    };
    // Reads of every input as `to` is, beside the last one as a lane of it.
    let alike = |from: &[Argument], by_lane: bool| {
        let last = from.len().checked_sub(1)?;
        from.iter()
            .enumerate()
            .map(|(i, argument)| {
                let read = match (argument.view, to.view) {
                    (View::Whole(a), View::Whole(b)) if a == b => Read::Whole,
                    (View::Low(a), View::Low(b)) if a == b => Read::Low,
                    (View::Lane(a, lane), View::Whole(b) | View::Low(b))
                        if a == b && by_lane && i == last =>
                    {
                        Read::Lane(a, lane)
                    }
                    _ => return None,
                };
                Some((argument.operand, read))
            })
            .collect::<Option<SmallVec<[(usize, Read); 6]>>>()
    };
    let write = match to.view {
        View::Whole(_) => Write::Whole,
        View::Low(_) => Write::Low,
        View::Scalar(bytes) => Write::Scalar(bytes),
        View::Lane(shape, lane) => {
            let [from] = inputs else {
                return None;
            };
            let read = match from.view {
                View::General => Read::General(shape),
                View::Lane(a, lane) if a == shape => Read::Lane(a, lane),
                _ => return None,
            };
            let reads = smallvec![(from.operand, read)];
            let inserts = matches!(name, "ins" | "mov") && immediate.is_none();
            return inserts
                .then(|| finish(Action::Move, shape, reads, Write::Lane(lane)))
                .flatten();
        }
        View::General => return None,
    };
    if let View::Whole(shape) | View::Low(shape) = to.view
        && let Some((action, takes, updates, sizes)) =
            lanewise(name, immediate.is_some(), inputs.len())
    {
        let compares = matches!(action, Action::Compare(_) | Action::CompareFloats(_));
        let with_zero = compares && immediate.is_some();
        if with_zero && immediate != Some(0)
            || inputs.len() + usize::from(updates) + usize::from(with_zero) != takes
            || !with_zero && immediate.is_some() != action.takes_immediate()
            || sizes & lane_bytes(shape) == 0
        {
            return None;
        }
        let from = if updates { arguments } else { inputs };
        let mut reads = alike(from, multiplies(name))?;
        // `zip1` never reads the high halves. The others read two low halves
        // together.
        if name == "zip1"
            || write == Write::Low && matches!(action, Action::Pairwise(_) | Action::Unzip(_))
        {
            for (_, read) in &mut reads {
                *read = Read::Low;
            }
        }
        let shape = match action {
            Action::Binary(op) | Action::Pairwise(op) if op.is_float() => floats(shape),
            Action::Unary(op) if op.is_float() => floats(shape),
            Action::FusedMultiplyAdd => floats(shape),
            Action::Neon(op) if !op.accepts(Type::Vector(shape)) => floats(shape),
            _ => shape,
        };
        return finish(action, shape, reads, write);
    }
    let (base, high) = match name.strip_suffix('2') {
        Some(base) => (base, true),
        None => (name, false),
    };
    if let View::Whole(shape) = to.view
        && let Some((action, takes, updates)) = widening(base)
        && let Some(half) = lanes_of(lane_bytes(shape) / 2)
    {
        if inputs.len() + usize::from(updates) != takes
            || immediate.is_some() != action.takes_immediate()
        {
            return None;
        }
        let wide_first = updates || matches!(name.as_bytes(), [.., b'w'] | [.., b'w', b'2']);
        let from = if updates { arguments } else { inputs };
        let last = from.len() - 1;
        let reads = from
            .iter()
            .enumerate()
            .map(|(i, argument)| {
                let read = match argument.view {
                    View::Whole(a) if wide_first && i == 0 && a == shape => Read::Whole,
                    _ if wide_first && i == 0 => return None,
                    View::Low(a) if !high && a == half => Read::Low,
                    View::Whole(a) if high && a == half => Read::High,
                    View::Lane(a, lane) if a == half && i == last && base.contains("ml") => {
                        Read::Lane(a, lane)
                    }
                    // `sqdmull` ends as `smull` does.
                    View::Lane(a, lane) if a == half && i == last && base.ends_with("mull") => {
                        Read::Lane(a, lane)
                    }
                    _ => return None,
                };
                Some((argument.operand, read))
            })
            .collect::<Option<_>>()?;
        let shape = match action {
            Action::Neon(N::Fcvtl) => floats(shape),
            _ => shape,
        };
        return finish(action, shape, reads, Write::Whole);
    }
    if let Some((action, takes)) = narrowing(base) {
        let (shape, write) = match to.view {
            View::Whole(shape) if high => (shape, Write::High),
            View::Low(shape) if !high => (shape, Write::Low),
            _ => return None,
        };
        let wide = lanes_of(lane_bytes(shape) * 2)?;
        if inputs.len() != takes
            || immediate.is_some() != action.takes_immediate()
            || inputs.iter().any(|a| a.view != View::Whole(wide))
        {
            return None;
        }
        let reads = inputs.iter().map(|a| (a.operand, Read::Whole)).collect();
        let shape = match action {
            Action::Neon(N::Fcvtn) => floats(shape),
            _ => shape,
        };
        return finish(action, shape, reads, write);
    }
    if immediate.is_some() {
        return None;
    }
    if let "tbl" | "tbx" = name {
        // The table's registers are whole, whatever the size of the result.
        let (indices, table) = inputs.split_last()?;
        let shape = VectorType::I8x16;
        if indices.view != to.view
            || !matches!(to.view, View::Whole(s) | View::Low(s) if s == shape)
            || table.iter().any(|a| a.view != View::Whole(shape))
        {
            return None;
        }
        let extends = name == "tbx";
        let op = match (extends, table.len()) {
            (false, 1) => N::Tbl1,
            (false, 2) => N::Tbl2,
            (false, 3) => N::Tbl3,
            (false, 4) => N::Tbl4,
            (true, 1) => N::Tbx1,
            (true, 2) => N::Tbx2,
            (true, 3) => N::Tbx3,
            (true, 4) => N::Tbx4,
            _ => return None,
        };
        let part = match to.view {
            View::Whole(_) => Read::Whole,
            _ => Read::Low,
        };
        let mut reads = SmallVec::new();
        if extends {
            reads.push((to.operand, part));
        }
        reads.extend(table.iter().map(|a| (a.operand, Read::Whole)));
        reads.push((indices.operand, part));
        return finish(Action::Neon(op), shape, reads, write);
    }
    match (name, inputs) {
        ("dup", [from]) if to.view == View::Scalar(8) => {
            let read = match from.view {
                View::Lane(VectorType::I64x2, 0) => Read::Low,
                View::Lane(VectorType::I64x2, _) => Read::High,
                _ => return None,
            };
            let reads = smallvec![(from.operand, read)];
            finish(Action::Move, VectorType::I64x2, reads, Write::Low)
        }
        ("dup", [from]) => {
            let (View::Whole(shape) | View::Low(shape)) = to.view else {
                return None;
            };
            let read = match from.view {
                View::General => Read::General(shape),
                View::Lane(a, lane) if a == shape => Read::Lane(a, lane),
                _ => return None,
            };
            let reads = smallvec![(from.operand, read)];
            finish(Action::Move, shape, reads, write)
        }
        ("fmov", [from]) if from.view == to.view && to.view == View::Scalar(8) => finish(
            Action::Move,
            VectorType::I64x2,
            smallvec![(from.operand, Read::Low)],
            Write::Low,
        ),
        ("saddlp" | "uaddlp" | "sadalp" | "uadalp", [from]) => {
            let (View::Whole(shape) | View::Low(shape)) = to.view else {
                return None;
            };
            let half = lanes_of(lane_bytes(shape) / 2)?;
            let read = match (from.view, to.view) {
                (View::Whole(a), View::Whole(_)) if a == half => Read::Whole,
                (View::Low(a), View::Low(_)) if a == half => Read::Low,
                _ => return None,
            };
            let mut reads: SmallVec<_> = smallvec![(from.operand, read)];
            let action = match name {
                "saddlp" => Action::Convert(ConvertOp::SpairwiseAddLong),
                "uaddlp" => Action::Convert(ConvertOp::UpairwiseAddLong),
                _ => {
                    let own = match to.view {
                        View::Whole(_) => Read::Whole,
                        _ => Read::Low,
                    };
                    reads.insert(0, (to.operand, own));
                    Action::Neon(if name == "sadalp" {
                        N::Sadalp
                    } else {
                        N::Uadalp
                    })
                }
            };
            finish(action, shape, reads, write)
        }
        (_, [from]) if matches!(write, Write::Scalar(_)) => {
            let (View::Whole(shape) | View::Low(shape)) = from.view else {
                return None;
            };
            let Write::Scalar(bytes) = write else {
                return None;
            };
            let op = match name {
                "addv" => VectorReduceOp::Add,
                "addp" if from.view == View::Whole(VectorType::I64x2) => VectorReduceOp::Add,
                "sminv" => VectorReduceOp::Smin,
                "smaxv" => VectorReduceOp::Smax,
                "uminv" => VectorReduceOp::Umin,
                "umaxv" => VectorReduceOp::Umax,
                "saddlv" | "uaddlv" => {
                    let op = if name == "saddlv" {
                        N::Saddlv
                    } else {
                        N::Uaddlv
                    };
                    let read = match from.view {
                        View::Whole(_) => Read::Whole,
                        _ => Read::Zeroed,
                    };
                    let shape = lanes_of(lane_bytes(shape) * 2)?;
                    if bytes != lane_bytes(shape) {
                        return None;
                    }
                    let reads = smallvec![(from.operand, read)];
                    return finish(Action::Neon(op), shape, reads, write);
                }
                "faddp" | "fminp" | "fmaxp" => {
                    // Both lanes there are: `{1:v}.2s` or `{1:v}.2d`.
                    let op = match name {
                        "faddp" => V::Fpadd,
                        "fminp" => V::Fpmin,
                        _ => V::Fpmax,
                    };
                    let read = match from.view {
                        View::Low(VectorType::I32x4) => Read::Low,
                        View::Whole(VectorType::I64x2) => Read::Whole,
                        _ => return None,
                    };
                    if bytes != lane_bytes(shape) {
                        return None;
                    }
                    let from = (from.operand, read);
                    let action = Action::Pairwise(op);
                    return finish(action, floats(shape), smallvec![from, from], write);
                }
                _ => return None,
            };
            let long_enough = match from.view {
                View::Low(_) => lane_bytes(shape) <= H,
                _ => lane_bytes(shape) <= S || name == "addp",
            };
            if bytes != lane_bytes(shape) || !long_enough {
                return None;
            }
            let read = match from.view {
                View::Whole(_) => Read::Whole,
                _ if op == VectorReduceOp::Add => Read::Zeroed,
                _ => Read::Twice,
            };
            let reads = smallvec![(from.operand, read)];
            finish(Action::Reduce(op), shape, reads, write)
        }
        ("sha256h" | "sha256h2", [b, c]) => {
            let words = View::Whole(VectorType::I32x4);
            let whole = View::Scalar(16);
            if to.view != whole || b.view != whole || c.view != words {
                return None;
            }
            let id = if name == "sha256h" {
                Intrinsic::Aarch64Sha256h
            } else {
                Intrinsic::Aarch64Sha256h2
            };
            let reads = arguments.iter().map(|a| (a.operand, Read::Whole));
            let reads = reads.collect();
            finish(
                Action::Intrinsic(id),
                VectorType::I32x4,
                reads,
                Write::Whole,
            )
        }
        ("sha256su0", [_]) | ("sha256su1", [_, _]) => {
            let words = View::Whole(VectorType::I32x4);
            if arguments.iter().any(|a| a.view != words) {
                return None;
            }
            let id = if name == "sha256su0" {
                Intrinsic::Aarch64Sha256su0
            } else {
                Intrinsic::Aarch64Sha256su1
            };
            let reads = arguments.iter().map(|a| (a.operand, Read::Whole));
            let reads = reads.collect();
            finish(
                Action::Intrinsic(id),
                VectorType::I32x4,
                reads,
                Write::Whole,
            )
        }
        _ => None,
    }
}

impl Action {
    fn takes_immediate(self) -> bool {
        match self {
            Action::Shift(_) | Action::Extract | Action::Widen { .. } => true,
            Action::Neon(op) => VectorType::ALL_128
                .into_iter()
                .any(|shape| op.immediate_range(Type::Vector(shape)).is_some()),
            _ => false,
        }
    }
}

impl Step {
    /// Whether keel has the operation, and for this immediate.
    fn is_valid(&self) -> bool {
        let lane = i64::from(lane_bytes(self.shape) * 8);
        match (self.action, self.immediate) {
            (Action::Neon(op), immediate) => {
                let ty = self.result_type();
                op.accepts(ty)
                    && match op.immediate_range(ty) {
                        Some(range) => immediate.is_some_and(|by| range.contains(&by)),
                        None => immediate.is_none(),
                    }
            }
            (Action::Shift(V::Shl), Some(by)) => (0..lane).contains(&by),
            (Action::Shift(_), Some(by)) => (1..=lane).contains(&by),
            (Action::Widen { .. }, Some(by)) => (0..lane / 2).contains(&by),
            (Action::Extract, Some(by)) => {
                (0..if self.write == Write::Low { 8 } else { 16 }).contains(&by)
            }
            _ => true,
        }
    }

    fn result_type(&self) -> Type {
        match self.action {
            Action::Neon(op) if op.is_reduction() => self.shape.lane_type(),
            _ => Type::Vector(self.shape),
        }
    }
}

/// How `template` computes its outputs in vector registers, if keel has the
/// operations. `values` are the types of its operands' values.
pub(super) fn plan(
    template: &[flux_hir::AsmTemplatePiece],
    registers: &[flux_hir::AsmRegister],
    values: &[Option<Type>],
    constant: impl FnMut(usize) -> Option<i64>,
) -> Option<Plan> {
    let mut reader = Reader {
        pieces: template.iter(),
        text: "",
        registers,
        constant,
    };
    // What each register holds: a whole vector, its low half, or nothing yet.
    #[derive(Clone, Copy, PartialEq)]
    enum Held {
        Whole,
        Low,
        Scalar(Type),
        General(Type),
        Nothing,
    }
    let mut held: SmallVec<[Held; 6]> = registers
        .iter()
        .zip(values)
        .map(|(register, ty)| match ty {
            _ if register.output_only() => Held::Nothing,
            Some(Type::Vector(_)) => Held::Whole,
            Some(ty) if register.class() == flux_hir::AsmRegister::Reg => Held::General(*ty),
            Some(Type::F64) => Held::Low,
            Some(ty) => Held::Scalar(*ty),
            None => Held::Nothing,
        })
        .collect();
    let mut steps = SmallVec::new();
    while let Some(instruction) = reader.instruction()? {
        let step = step(&instruction)?;
        let readable = step.reads.iter().all(|&(operand, read)| {
            match (held[operand], read) {
                (Held::Whole, _) | (Held::Low, Read::Low | Read::Twice | Read::Zeroed) => true,
                (Held::Low, Read::Lane(shape, lane)) => lane < shape.lanes() / 2,
                // A number by which lanes are multiplied.
                (Held::Scalar(Type::F32), Read::Lane(shape, 0)) => lane_bytes(shape) == 4,
                (Held::General(ty), Read::General(shape)) => {
                    ty.is_int() && ty.bytes().is_some_and(|b| b >= lane_bytes(shape))
                }
                _ => false,
            }
        });
        // An instruction may read what it writes only in an operand for both.
        if !readable
            || registers[step.to].input_only()
            || step.write == Write::High && !matches!(held[step.to], Held::Whole | Held::Low)
        {
            return None;
        }
        held[step.to] = match step.write {
            Write::Lane(lane) => match held[step.to] {
                Held::Low if lane >= step.shape.lanes() / 2 => return None,
                own @ (Held::Whole | Held::Low) => own,
                _ => return None,
            },
            Write::Whole | Write::High => Held::Whole,
            Write::Low => Held::Low,
            Write::Scalar(8) => Held::Scalar(Type::F64),
            Write::Scalar(_) => Held::Scalar(Type::F32),
        };
        steps.push(step);
    }
    let outputs: SmallVec<[usize; 2]> = (0..registers.len())
        .filter(|&i| !registers[i].input_only())
        .collect();
    let fits = outputs.iter().all(|&i| match held[i] {
        Held::Whole => values[i] == Some(BYTES),
        Held::Low => values[i] == Some(HALF),
        Held::Scalar(ty) => values[i] == Some(ty),
        Held::General(_) | Held::Nothing => false,
    });
    (fits && !steps.is_empty()).then_some(Plan { steps, outputs })
}

/// A template that loads or stores the interleaved lanes of several registers.
pub(super) struct Transfer {
    op: N,
    shape: VectorType,
    /// The operand of each register, in the order of the list.
    vectors: SmallVec<[usize; 4]>,
    address: usize,
}

pub(super) fn transfer(
    template: &[flux_hir::AsmTemplatePiece],
    registers: &[flux_hir::AsmRegister],
) -> Option<Transfer> {
    let mut reader = Reader {
        pieces: template.iter(),
        text: "",
        registers,
        constant: |_| None,
    };
    let (op, count, loads) = match reader.word() {
        "ld2" => (N::Ld2, 2, true),
        "ld3" => (N::Ld3, 3, true),
        "ld4" => (N::Ld4, 4, true),
        "st2" => (N::St2, 2, false),
        "st3" => (N::St3, 3, false),
        "st4" => (N::St4, 4, false),
        _ => return None,
    };
    if !reader.eat(" {") {
        return None;
    }
    let mut view = None;
    let mut vectors = SmallVec::new();
    for i in 0..count {
        if i != 0 && !reader.eat(", ") {
            return None;
        }
        let register = reader.register()?;
        if *view.get_or_insert(register.view) != register.view
            || registers[register.operand].input_only() == loads
        {
            return None;
        }
        vectors.push(register.operand);
    }
    let shape = match view? {
        View::Whole(shape) => shape,
        View::Low(shape) => VectorType::for_lane(shape.lane_type(), 8)?,
        _ => return None,
    };
    if !reader.eat("}, [") {
        return None;
    }
    let (address, None | Some('x')) = reader.operand()? else {
        return None;
    };
    let ends = reader.eat("]") && reader.text.is_empty() && reader.pieces.as_slice().is_empty();
    let outputs = registers.iter().filter(|r| !r.input_only()).count();
    let addressed = registers[address].class() == flux_hir::AsmRegister::Reg;
    (ends && addressed && outputs == if loads { count } else { 0 }).then_some(Transfer {
        op,
        shape,
        vectors,
        address,
    })
}

impl Lower<'_, '_, '_> {
    /// Does `transfer`, and gives the values that it loads by operand.
    pub(super) fn neon_transfer(
        &mut self,
        transfer: &Transfer,
        values: &[Option<Value>],
    ) -> Vec<Value> {
        let ty = Type::Vector(transfer.shape);
        let mut arguments = vec![values[transfer.address].expect("an address")];
        if transfer.op.result_count() == 0 {
            for &operand in &transfer.vectors {
                let value = values[operand].expect("a register's value");
                arguments.push(self.bits_as(ty, value));
            }
        }
        let inst = (self.b.ins()).neon_memory(transfer.op, ty, &arguments);
        let results = self.b.function().inst_results(inst).to_vec();
        let mut outputs: Vec<_> = transfer.vectors.iter().copied().zip(results).collect();
        outputs.sort_by_key(|&(operand, _)| operand);
        let packed = packed(u64::from(transfer.shape.bytes()));
        (outputs.into_iter())
            .map(|(_, value)| self.bits_as(packed, value))
            .collect()
    }

    /// The values `plan` computes from the template's operands.
    pub(super) fn neon_plan(&mut self, plan: &Plan, values: &[Option<Value>]) -> Vec<Value> {
        let mut registers: SmallVec<[Option<Value>; 6]> = values.into();
        for step in &plan.steps {
            let operands: SmallVec<[Value; 6]> = step
                .reads
                .iter()
                .map(|&(operand, read)| {
                    let value = registers[operand].expect("a register's value");
                    self.read_vector(value, read)
                })
                .collect();
            let result = self.vector_step(step, &operands);
            registers[step.to] = Some(match step.write {
                Write::Whole => self.bits_as(BYTES, result),
                Write::Low => self.low_half(result),
                Write::High => {
                    let own = registers[step.to].expect("a register's value");
                    let own = self.read_vector(own, Read::Low);
                    let whole = self.join_halves(own, result);
                    self.bits_as(BYTES, whole)
                }
                Write::Scalar(bytes) => self.vector_scalar(result, bytes),
                Write::Lane(lane) => {
                    let own = registers[step.to].expect("a register's value");
                    let half = !self.b.function().value_type(own).is_vector();
                    let own = self.read_vector(own, Read::Whole);
                    // The type that the new lane has already.
                    let shape = match self.b.function().value_type(result) {
                        Type::Vector(shape) if shape.lanes() == step.shape.lanes() => shape,
                        _ => step.shape,
                    };
                    let own = self.bits_as(Type::Vector(shape), own);
                    let from = self.bits_as(Type::Vector(shape), result);
                    let mut order: Vec<_> = (0..shape.lanes()).collect();
                    order[usize::from(lane)] += shape.lanes();
                    let whole = match self.splatted(from) {
                        Some(value) => self.b.ins().vinsert(own, value, lane),
                        None => self.b.ins().vshuffle(own, from, order),
                    };
                    if half {
                        self.low_half(whole)
                    } else {
                        self.bits_as(BYTES, whole)
                    }
                }
            });
        }
        (plan.outputs.iter())
            .map(|&i| registers[i].expect("a template's output"))
            .collect()
    }

    fn bits_as(&mut self, ty: Type, value: Value) -> Value {
        if self.b.function().value_type(value) == ty {
            value
        } else {
            self.b.ins().convert(ConvertOp::Bitcast, ty, value)
        }
    }

    fn low_half(&mut self, value: Value) -> Value {
        let halves = self.bits_as(Type::Vector(VectorType::F64x2), value);
        self.b.ins().vextract(halves, 0)
    }

    /// The low halves of both, the first one's lowest.
    fn join_halves(&mut self, low: Value, high: Value) -> Value {
        let low = self.bits_as(HALVES, low);
        let high = self.bits_as(HALVES, high);
        self.b.ins().vshuffle(low, high, vec![0, 2])
    }

    /// A scalar result in the type that the register's value has.
    fn vector_scalar(&mut self, value: Value, bytes: u32) -> Value {
        let ty = self.b.function().value_type(value);
        match (ty, bytes) {
            (Type::Vector(shape), _) if shape.lane_type().is_float() => {
                self.b.ins().vextract(value, 0)
            }
            (_, 8) => self.bits_as(Type::F64, value),
            (Type::I32, _) => self.bits_as(Type::F32, value),
            _ => {
                let wide = self.b.ins().convert(ConvertOp::Uext, Type::I32, value);
                self.bits_as(Type::F32, wide)
            }
        }
    }

    /// The number in every lane of `vector`.
    fn splatted(&self, vector: Value) -> Option<Value> {
        let f = self.b.function();
        match f.value_def(f.resolve(vector)) {
            keel_ir::ValueDef::Result(inst, _) => match *f.inst_data(inst) {
                keel_ir::InstData::VectorSplat { arg, .. } => Some(arg),
                _ => None,
            },
            _ => None,
        }
    }

    fn read_vector(&mut self, value: Value, read: Read) -> Value {
        if let Read::General(shape) = read {
            let lane = shape.lane_type();
            let value = if self.b.function().value_type(value) == lane {
                value
            } else {
                self.b.ins().trunc(lane, value)
            };
            return self.b.ins().vsplat(Type::Vector(shape), value);
        }
        let whole = match self.b.function().value_type(value) {
            Type::Vector(_) => value,
            ty => {
                // Both halves are the low one.
                let lanes = VectorType::for_lane(ty, 16).expect("a floating-point lane");
                self.b.ins().vsplat(Type::Vector(lanes), value)
            }
        };
        let vector = self.b.function().value_type(value).is_vector();
        match read {
            Read::Whole | Read::Low | Read::General(_) => whole,
            Read::Twice if !vector => whole,
            Read::High | Read::Twice => {
                let lane = u8::from(matches!(read, Read::High));
                let halves = self.bits_as(HALVES, whole);
                self.b.ins().vshuffle(halves, halves, vec![lane; 2])
            }
            Read::Zeroed => {
                let zero = self.splat(VectorType::I64x2, 0);
                self.join_halves(whole, zero)
            }
            // Every lane is the number already.
            Read::Lane(..) if self.b.function().value_type(value) == Type::F32 => whole,
            Read::Lane(shape, lane) => {
                let lanes = self.bits_as(Type::Vector(shape), whole);
                let order = vec![lane; usize::from(shape.lanes())];
                self.b.ins().vshuffle(lanes, lanes, order)
            }
        }
    }

    fn vector_step(&mut self, step: &Step, operands: &[Value]) -> Value {
        let shape = step.shape;
        let ty = Type::Vector(shape);
        let immediate = step.immediate.unwrap_or(0);
        let low = step.write == Write::Low;
        let get = |this: &mut Self, i: usize| this.bits_as(ty, operands[i]);
        let not = |this: &mut Self, value| {
            let ones = this.splat(shape, -1);
            this.b.ins().vector_binary(V::Xor, value, ones)
        };
        match step.action {
            Action::Move => operands[0],
            Action::Binary(op) => {
                let (a, b) = (get(self, 0), get(self, 1));
                self.b.ins().vector_binary(op, a, b)
            }
            Action::Pairwise(op) => {
                // The low halves side by side have their pairs in the low half.
                let (a, b) = if low {
                    let both = self.join_halves(operands[0], operands[1]);
                    (both, both)
                } else {
                    (operands[0], operands[1])
                };
                let (a, b) = (self.bits_as(ty, a), self.bits_as(ty, b));
                self.b.ins().vector_binary(op, a, b)
            }
            Action::Unary(UnaryOp::Bnot) => {
                let a = get(self, 0);
                not(self, a)
            }
            Action::Unary(op) => {
                let a = get(self, 0);
                self.b.ins().vector_unary(op, a)
            }
            Action::Compare(condition) => {
                let a = get(self, 0);
                let b = match operands {
                    [_] => self.splat(shape, 0),
                    _ => get(self, 1),
                };
                self.b.ins().vicmp(condition, a, b)
            }
            Action::CompareFloats(condition) => {
                let shape = floats(shape);
                let a = self.bits_as(Type::Vector(shape), operands[0]);
                let b = match operands {
                    [_] => self.splat(shape, 0),
                    _ => self.bits_as(Type::Vector(shape), operands[1]),
                };
                self.b.ins().vfcmp(condition, a, b)
            }
            Action::Test => {
                let (a, b) = (get(self, 0), get(self, 1));
                let both = self.b.ins().vector_binary(V::And, a, b);
                let zero = self.splat(shape, 0);
                self.b.ins().vicmp(IntCC::Ne, both, zero)
            }
            Action::MultiplyAdd(op) => {
                let (sum, a, b) = (get(self, 0), get(self, 1), get(self, 2));
                let product = self.b.ins().vector_binary(V::Imul, a, b);
                self.b.ins().vector_binary(op, sum, product)
            }
            Action::FusedMultiplyAdd => {
                let (sum, a, b) = (get(self, 0), get(self, 1), get(self, 2));
                self.b.ins().fma(a, b, sum)
            }
            Action::Clear | Action::OrNot => {
                let (a, b) = (get(self, 0), get(self, 1));
                let b = not(self, b);
                let op = match step.action {
                    Action::Clear => V::And,
                    _ => V::Or,
                };
                self.b.ins().vector_binary(op, a, b)
            }
            Action::Select => {
                let (mask, a, b) = (get(self, 0), get(self, 1), get(self, 2));
                let either = self.b.ins().vector_binary(V::Xor, a, b);
                let either = self.b.ins().vector_binary(V::And, either, mask);
                self.b.ins().vector_binary(V::Xor, either, b)
            }
            Action::Shift(op) => {
                let a = get(self, 0);
                let width = i64::from(lane_bytes(shape) * 8);
                // The IR has no shift by the width of a lane.
                let by = match op {
                    V::Ushr if immediate == width => return self.splat(shape, 0),
                    _ => immediate.min(width - 1),
                };
                let by = self.splat(shape, by);
                self.b.ins().vector_binary(op, a, by)
            }
            Action::Extract => {
                let (a, b) = if low {
                    let both = self.join_halves(operands[0], operands[1]);
                    (both, both)
                } else {
                    (operands[0], operands[1])
                };
                let (a, b) = (self.bits_as(ty, a), self.bits_as(ty, b));
                let order = (0..16).map(|i| i + immediate as u8).collect();
                self.b.ins().vshuffle(a, b, order)
            }
            Action::Lanes(lane) => {
                let a = get(self, 0);
                let lanes = shape.lanes();
                let order: Vec<u8> = (0..lanes).map(|i| lane(i, lanes)).collect();
                if let [_] = operands
                    && let Some(swaps) = byte_swaps(shape, &order)
                {
                    let mut value = a;
                    for &swap in swaps {
                        let swapped = self.bits_as(Type::Vector(swap), value);
                        value = self.b.ins().vector_unary(UnaryOp::Bswap, swapped);
                    }
                    return self.bits_as(ty, value);
                }
                let b = match operands {
                    [_] => a,
                    _ => get(self, 1),
                };
                self.b.ins().vshuffle(a, b, order)
            }
            Action::Unzip(first) => {
                let (a, b) = if low {
                    let both = self.join_halves(operands[0], operands[1]);
                    (both, both)
                } else {
                    (operands[0], operands[1])
                };
                let (a, b) = (self.bits_as(ty, a), self.bits_as(ty, b));
                let order = (0..shape.lanes()).map(|i| 2 * i + first).collect();
                self.b.ins().vshuffle(a, b, order)
            }
            Action::ZipHigh => {
                let (a, b) = (get(self, 0), get(self, 1));
                let n = shape.lanes();
                // The high half of the low halves' lanes in turn.
                let first = if low { 0 } else { n / 2 };
                let order = (0..n).map(|i| first + i / 2 + i % 2 * n).collect();
                let zipped = self.b.ins().vshuffle(a, b, order);
                if low {
                    self.read_vector(zipped, Read::High)
                } else {
                    zipped
                }
            }
            Action::Neon(op) => {
                let result = step.result_type();
                let types = op.operand_types(result).expect("a checked operation");
                let mut arguments: SmallVec<[Value; 6]> = operands
                    .iter()
                    .zip(&types)
                    .map(|(&value, &ty)| self.bits_as(ty, value))
                    .collect();
                if step.immediate.is_some() {
                    arguments.push(self.b.ins().iconst(Type::I32, immediate));
                }
                self.b.ins().neon(op, result, &arguments)
            }
            Action::Widen { signed } => {
                let half = lanes_of(lane_bytes(shape) / 2).expect("a narrower lane");
                let a = self.bits_as(Type::Vector(half), operands[0]);
                let op = if signed {
                    ConvertOp::SwidenLow
                } else {
                    ConvertOp::UwidenLow
                };
                let wide = self.b.ins().convert(op, ty, a);
                if immediate == 0 {
                    return wide;
                }
                let by = self.splat(shape, immediate);
                self.b.ins().vector_binary(V::Shl, wide, by)
            }
            Action::Convert(op) => {
                let from = match op {
                    ConvertOp::NarrowLow => lane_bytes(shape) * 2,
                    _ => lane_bytes(shape) / 2,
                };
                let from = Type::Vector(lanes_of(from).expect("a lane's width"));
                let a = self.bits_as(from, operands[0]);
                self.b.ins().convert(op, ty, a)
            }
            Action::Reduce(op) => {
                let a = get(self, 0);
                self.b.ins().vector_reduce(op, a)
            }
            Action::Intrinsic(id) => {
                let arguments: SmallVec<[Value; 6]> =
                    (0..operands.len()).map(|i| get(self, i)).collect();
                let inst = self.b.ins().intrinsic(id, &arguments);
                self.b.function().inst_results(inst)[0]
            }
        }
    }

    fn splat(&mut self, shape: VectorType, value: i64) -> Value {
        let value = match shape.lane_type() {
            Type::F32 => self.b.ins().f32const(value as f32),
            Type::F64 => self.b.ins().f64const(value as f64),
            lane => self.b.ins().iconst(lane, value),
        };
        self.b.ins().vsplat(Type::Vector(shape), value)
    }
}
