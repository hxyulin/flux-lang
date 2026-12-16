//! NEON instructions in `asm!` that keel's IR expresses.
//!
//! flux's `core::arch` writes an intrinsic as the instruction it stands for.
//! To keel, assembly is opaque: it folds no constant in it, and a function
//! that contains any cannot use the argument registers for its values. A
//! template of one instruction that only computes one 16-byte vector from
//! others becomes the operation it performs, which keel selects the same
//! instruction for.

use keel_ir::{VectorBinaryOp, VectorType};

use super::*;

#[derive(Clone, Copy)]
enum Kind {
    Binary(VectorBinaryOp),
    /// All ones in the lanes where the comparison holds.
    Compare(IntCC),
    /// Adds the product of the last two operands to the first, or subtracts it.
    MultiplyAdd(VectorBinaryOp),
    /// `a & !b`.
    Clear,
    Not,
    /// The bits of the second operand where the first has ones, else of the third.
    Select,
    /// By a constant, the last operand.
    Shift(VectorBinaryOp),
    /// The bytes from this one on, a constant, of both operands together.
    Extract,
    Neon(keel_ir::NeonIntrinsic),
    /// For each lane of as many, which lane of the operands it is.
    Lanes(fn(u8, u8) -> u8),
}

impl Kind {
    fn takes_constant(self) -> bool {
        matches!(self, Kind::Shift(_) | Kind::Extract)
    }
}

pub(super) struct Operation {
    kind: Kind,
    shape: VectorType,
    /// The template's operands: the result, then the inputs. A comparison
    /// with one input is with zero.
    operands: SmallVec<[usize; 4]>,
}

/// The instruction in `template`, if an [`Operation`] does the same.
pub(super) fn operation(
    template: &[flux_hir::AsmTemplatePiece],
    registers: &[flux_hir::AsmRegister],
) -> Option<Operation> {
    use flux_hir::AsmRegister::{Const, InputVreg, OutputVreg, Vreg};
    use flux_hir::AsmTemplatePiece::{Operand, Text};
    let [Text(name), rest @ ..] = template else {
        return None;
    };
    let mut operands = SmallVec::new();
    let mut arrangement = None;
    let mut rest = rest.iter();
    let mut immediate = false;
    let mut zero = false;
    while let Some(piece) = rest.next() {
        let Operand { index, modifier } = piece else {
            return None;
        };
        if immediate || zero {
            return None;
        }
        operands.push(*index as usize);
        let after = match rest.next() {
            Some(Text(text)) => text.as_str(),
            Some(Operand { .. }) => return None,
            None => "",
        };
        if *modifier != Some('v') {
            // Only a constant has no register to name.
            immediate = modifier.is_none() && after.is_empty() && operands.len() > 2;
            if !immediate {
                return None;
            }
            continue;
        }
        let (this, separator) = after.split_once(", ").unwrap_or((after, ""));
        if *arrangement.get_or_insert(this) != this || !matches!(separator, "" | "#" | "#0") {
            return None;
        }
        zero = separator == "#0";
    }
    let shape = match arrangement? {
        ".16b" => VectorType::I8x16,
        ".8h" => VectorType::I16x8,
        ".4s" => VectorType::I32x4,
        ".2d" => VectorType::I64x2,
        _ => return None,
    };
    let (kind, inputs) = kind(name.as_str().strip_suffix(' ')?)?;
    if zero && !matches!(kind, Kind::Compare(_))
        || operands.len() + usize::from(zero) != 1 + inputs
        || immediate != kind.takes_constant()
    {
        return None;
    }
    let updates = matches!(kind, Kind::MultiplyAdd(_) | Kind::Select);
    let fits = operands.iter().enumerate().all(|(i, &operand)| {
        match (i, registers[operand]) {
            (0, Vreg) => true,
            (0, OutputVreg) => !updates,
            (_, Const) => immediate,
            (1.., InputVreg) => true,
            // An input and output that is read here and written as the result.
            (1.., Vreg) => operand == operands[0],
            _ => false,
        }
    });
    fits.then_some(Operation {
        kind,
        shape,
        operands,
    })
}

/// What an instruction does, and from how many operands beside its result.
fn kind(name: &str) -> Option<(Kind, usize)> {
    use VectorBinaryOp as Op;
    let binary = |op| Some((Kind::Binary(op), 2));
    let compare = |condition| Some((Kind::Compare(condition), 2));
    match name {
        "add" => binary(Op::Iadd),
        "sub" => binary(Op::Isub),
        "mul" => binary(Op::Imul),
        "and" => binary(Op::And),
        "orr" => binary(Op::Or),
        "eor" => binary(Op::Xor),
        "addp" => binary(Op::Padd),
        "smin" => binary(Op::Smin),
        "smax" => binary(Op::Smax),
        "umin" => binary(Op::Umin),
        "umax" => binary(Op::Umax),
        "sqadd" => binary(Op::SaddSat),
        "uqadd" => binary(Op::UaddSat),
        "sqsub" => binary(Op::SsubSat),
        "uqsub" => binary(Op::UsubSat),
        "cmeq" => compare(IntCC::Eq),
        "cmgt" => compare(IntCC::Sgt),
        "cmge" => compare(IntCC::Sge),
        "cmhi" => compare(IntCC::Ugt),
        "cmhs" => compare(IntCC::Uge),
        "mla" => Some((Kind::MultiplyAdd(Op::Iadd), 2)),
        "mls" => Some((Kind::MultiplyAdd(Op::Isub), 2)),
        "bic" => Some((Kind::Clear, 2)),
        "mvn" => Some((Kind::Not, 1)),
        "bsl" => Some((Kind::Select, 2)),
        "shl" => Some((Kind::Shift(Op::Shl), 2)),
        "ushr" => Some((Kind::Shift(Op::Ushr), 2)),
        "sshr" => Some((Kind::Shift(Op::Sshr), 2)),
        "ext" => Some((Kind::Extract, 3)),
        "rev64" => Some((Kind::Lanes(|i, n| i ^ (n / 2 - 1)), 1)),
        "rev32" => Some((Kind::Lanes(|i, n| i ^ (n / 4 - 1)), 1)),
        "sqdmulh" => Some((Kind::Neon(keel_ir::NeonIntrinsic::Sqdmulh), 2)),
        "uzp1" => Some((Kind::Lanes(|i, _| 2 * i), 2)),
        "uzp2" => Some((Kind::Lanes(|i, _| 2 * i + 1), 2)),
        "zip1" => Some((Kind::Lanes(|i, n| i / 2 + i % 2 * n), 2)),
        "zip2" => Some((Kind::Lanes(|i, n| n / 2 + i / 2 + i % 2 * n), 2)),
        "trn1" => Some((Kind::Lanes(|i, n| i / 2 * 2 + i % 2 * n), 2)),
        "trn2" => Some((Kind::Lanes(|i, n| i / 2 * 2 + 1 + i % 2 * n), 2)),
        _ => None,
    }
}

impl Lower<'_, '_, '_> {
    /// The 16 bytes `operation` computes from the template's operands: their
    /// bytes are in `values`, except for constants.
    pub(super) fn neon_operation(
        &mut self,
        operation: &Operation,
        inputs: &[Operand],
        values: &[Option<Value>],
    ) -> Option<Value> {
        let ty = Type::Vector(operation.shape);
        let bytes = Type::Vector(VectorType::I8x16);
        let lanes = operation.shape.lanes();
        let mut registers = operation.operands.iter().filter_map(|&i| values[i]);
        if !registers.all(|value| self.b.function().value_type(value) == bytes) {
            return None;
        }
        let constant = if operation.kind.takes_constant() {
            let by = &inputs[*operation.operands.last().expect("a constant operand")];
            let by: u8 = self.ctx.assembly_integer(self.body, by)?.parse().ok()?;
            // The IR has no shift by the width of a lane.
            let end = match operation.kind {
                Kind::Extract => 16,
                _ => 128 / lanes,
            };
            Some(by).filter(|&by| by < end)?
        } else {
            0
        };
        let input = |this: &mut Self, i: usize| {
            let value = values[operation.operands[i]].expect("a vector operand");
            if ty == bytes {
                value
            } else {
                this.b.ins().convert(ConvertOp::Bitcast, ty, value)
            }
        };
        let a = input(self, 1);
        let one_input = operation.operands.len() == 2;
        let b = match operation.kind {
            Kind::Shift(_) => self.splat(operation.shape, constant.into()),
            Kind::Compare(_) if one_input => self.splat(operation.shape, 0),
            _ if one_input => a,
            _ => input(self, 2),
        };
        let not = |this: &mut Self, value| {
            let ones = this.splat(operation.shape, -1);
            this.b.ins().vector_binary(VectorBinaryOp::Xor, value, ones)
        };
        let value = match operation.kind {
            Kind::Binary(op) | Kind::Shift(op) => self.b.ins().vector_binary(op, a, b),
            Kind::Compare(condition) => self.b.ins().vicmp(condition, a, b),
            Kind::MultiplyAdd(op) => {
                let sum = input(self, 0);
                let product = self.b.ins().vector_binary(VectorBinaryOp::Imul, a, b);
                self.b.ins().vector_binary(op, sum, product)
            }
            Kind::Clear => {
                let b = not(self, b);
                self.b.ins().vector_binary(VectorBinaryOp::And, a, b)
            }
            Kind::Not => not(self, a),
            Kind::Select => {
                let mask = input(self, 0);
                let either = self.b.ins().vector_binary(VectorBinaryOp::Xor, a, b);
                let either = self
                    .b
                    .ins()
                    .vector_binary(VectorBinaryOp::And, either, mask);
                self.b.ins().vector_binary(VectorBinaryOp::Xor, either, b)
            }
            Kind::Extract => {
                let order = (0..lanes).map(|i| i + constant).collect();
                self.b.ins().vshuffle(a, b, order)
            }
            Kind::Neon(op) => self.b.ins().neon(op, ty, &[a, b]),
            Kind::Lanes(lane) => {
                let order = (0..lanes).map(|i| lane(i, lanes)).collect();
                self.b.ins().vshuffle(a, b, order)
            }
        };
        Some(if ty == bytes {
            value
        } else {
            self.b.ins().convert(ConvertOp::Bitcast, bytes, value)
        })
    }
    fn splat(&mut self, shape: VectorType, value: i64) -> Value {
        let value = self.b.ins().iconst(shape.lane_type(), value);
        self.b.ins().vsplat(Type::Vector(shape), value)
    }
}
