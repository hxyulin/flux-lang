//! Checked MIR templates stored in Fluxlib metadata.
use std::sync::Arc;

use crate::eval::{StaticProjection, Value};
use crate::*;
use flux_hir::flib::{Decode, Decoder, Encode, Encoder, Error, FlibItem, IdKind};
#[path = "flib_allocations.rs"]
mod allocations;
#[path = "flib_validate.rs"]
mod boundary;
#[path = "flib_chunks.rs"]
mod chunks;
#[path = "flib_closures.rs"]
mod closures;
#[path = "flib_integers.rs"]
mod integers;
#[path = "flib_storage.rs"]
mod storage;
#[path = "flib_suite.rs"]
mod suite;
#[path = "flib_values.rs"]
mod values;
pub(crate) use boundary::vtable as validate_vtable;
pub(crate) use chunks::MIN_INDEXED_FUNCTIONS;
pub use chunks::{
    DeferredFunctionSource, DeferredFunctions, EncodedFunctionGroups, FunctionGroupReuse,
};
pub use storage::{DeferredBytes, DeferredMirFile};
pub(crate) use suite::BuiltinPrefix;
pub use suite::StagedFunctions;
pub(crate) use values::DeferredValues;

impl FlibItem for LocalDecl {
    const KIND: IdKind = IdKind::Function;
    const REMAP: bool = false;
}
impl FlibItem for BasicBlockData {
    const KIND: IdKind = IdKind::Function;
    const REMAP: bool = false;
}

macro_rules! record {
 ($ty:ty { $($field:ident),* $(,)? }) => {
  impl Encode for $ty { fn encode(&self,e:&mut Encoder)->Result<(),Error> { e.nested(|e| { $(self.$field.encode(e)?;)* Ok(()) }) } }
  impl Decode for $ty { fn decode(d:&mut Decoder<'_>)->Result<Self,Error> { d.nested(|d| Ok(Self { $($field: Decode::decode(d)?,)* })) } }
 };
}
record!(CaptureUse {
    local,
    range,
    assigned,
    unique
});
record!(Upvars {
    kind,
    names,
    by_ref,
    mutable,
    annotated_refs,
    fixed_args
});
record!(Place { local, projection });
record!(LocalDecl { ty, kind });
record!(BasicBlockData {
    statements,
    terminator
});
record!(Statement { kind, range });

impl Encode for ProjectionElem {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Field(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Deref => {
                1u8.encode(e)?;
                Ok(())
            }
            Self::BoxDeref => {
                2u8.encode(e)?;
                Ok(())
            }
            Self::Downcast(v0) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Index(v0) => {
                4u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::ConstantIndex {
                offset,
                min_length,
                from_end,
            } => {
                5u8.encode(e)?;
                offset.encode(e)?;
                min_length.encode(e)?;
                from_end.encode(e)?;
                Ok(())
            }
            Self::Subslice { from, to, from_end } => {
                6u8.encode(e)?;
                from.encode(e)?;
                to.encode(e)?;
                from_end.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for ProjectionElem {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Field(Decode::decode(d)?)),
            1 => Ok(Self::Deref),
            2 => Ok(Self::BoxDeref),
            3 => Ok(Self::Downcast(Decode::decode(d)?)),
            4 => Ok(Self::Index(Decode::decode(d)?)),
            5 => Ok(Self::ConstantIndex {
                offset: Decode::decode(d)?,
                min_length: Decode::decode(d)?,
                from_end: Decode::decode(d)?,
            }),
            6 => Ok(Self::Subslice {
                from: Decode::decode(d)?,
                to: Decode::decode(d)?,
                from_end: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for LocalKind {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Return => {
                0u8.encode(e)?;
                Ok(())
            }
            Self::Param => {
                1u8.encode(e)?;
                Ok(())
            }
            Self::User { name, mutable } => {
                2u8.encode(e)?;
                name.encode(e)?;
                mutable.encode(e)?;
                Ok(())
            }
            Self::Temp => {
                3u8.encode(e)?;
                Ok(())
            }
            Self::Static(v0) => {
                4u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Overloaded { index, ty } => {
                5u8.encode(e)?;
                index.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for LocalKind {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Return),
            1 => Ok(Self::Param),
            2 => Ok(Self::User {
                name: Decode::decode(d)?,
                mutable: Decode::decode(d)?,
            }),
            3 => Ok(Self::Temp),
            4 => Ok(Self::Static(Decode::decode(d)?)),
            5 => Ok(Self::Overloaded {
                index: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for StatementKind {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Assign(v0, v1) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::StorageDead(v0) => {
                1u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::PlaceMention(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for StatementKind {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Assign(Decode::decode(d)?, Decode::decode(d)?)),
            1 => Ok(Self::StorageDead(Decode::decode(d)?)),
            2 => Ok(Self::PlaceMention(Decode::decode(d)?)),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for Rvalue {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::WithAddr(pointer, address) => {
                14u8.encode(e)?;
                pointer.encode(e)?;
                address.encode(e)
            }
            Self::OffsetOf(ty, fields) => {
                13u8.encode(e)?;
                ty.encode(e)?;
                fields.encode(e)
            }
            Self::Use(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::InlineAsm {
                template,
                registers,
                options,
                inputs,
            } => {
                1u8.encode(e)?;
                template.encode(e)?;
                registers.encode(e)?;
                options.encode(e)?;
                inputs.encode(e)?;
                Ok(())
            }
            Self::BinaryOp(v0, v1, v2) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                v2.encode(e)?;
                Ok(())
            }
            Self::UnaryOp(v0, v1) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Cast(v0, v1) => {
                4u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Aggregate(v0, v1) => {
                let literal = |operand: &Operand| match operand {
                    Operand::Const(Constant::Int { bits, ty }) => Some((*bits, *ty)),
                    _ => None,
                };
                if let AggregateKind::Array(element) = v0
                    && let Some(ty) = integers::table_type(v1, literal)
                    && *element == Ty::int(ty)
                    && integers::reserve(e, v1)
                {
                    15u8.encode(e)?;
                    return integers::encode(v1, ty, literal, e);
                }
                5u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Discriminant(v0) => {
                6u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::DiscriminantForDrop(v0) => {
                7u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Ref {
                raw,
                mutability,
                place,
                two_phase,
            } => {
                8u8.encode(e)?;
                raw.encode(e)?;
                mutability.encode(e)?;
                place.encode(e)?;
                two_phase.encode(e)?;
                Ok(())
            }
            Self::Len { place, borrows } => {
                9u8.encode(e)?;
                place.encode(e)?;
                borrows.encode(e)?;
                Ok(())
            }
            Self::Repeat(v0, v1) => {
                10u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Unsize(v0, v1) => {
                11u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Subslice { slice, start, end } => {
                12u8.encode(e)?;
                slice.encode(e)?;
                start.encode(e)?;
                end.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for Rvalue {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            15 => {
                let (ty, operands) =
                    integers::decode(d, |bits, ty| Operand::Const(Constant::Int { bits, ty }))?;
                Ok(Self::Aggregate(AggregateKind::Array(Ty::int(ty)), operands))
            }
            14 => Ok(Self::WithAddr(Decode::decode(d)?, Decode::decode(d)?)),
            13 => Ok(Self::OffsetOf(Decode::decode(d)?, Decode::decode(d)?)),
            0 => Ok(Self::Use(Decode::decode(d)?)),
            1 => Ok(Self::InlineAsm {
                template: Decode::decode(d)?,
                registers: Decode::decode(d)?,
                options: Decode::decode(d)?,
                inputs: Decode::decode(d)?,
            }),
            2 => Ok(Self::BinaryOp(
                Decode::decode(d)?,
                Decode::decode(d)?,
                Decode::decode(d)?,
            )),
            3 => Ok(Self::UnaryOp(Decode::decode(d)?, Decode::decode(d)?)),
            4 => Ok(Self::Cast(Decode::decode(d)?, Decode::decode(d)?)),
            5 => Ok(Self::Aggregate(Decode::decode(d)?, Decode::decode(d)?)),
            6 => Ok(Self::Discriminant(Decode::decode(d)?)),
            7 => Ok(Self::DiscriminantForDrop(Decode::decode(d)?)),
            8 => Ok(Self::Ref {
                raw: Decode::decode(d)?,
                mutability: Decode::decode(d)?,
                place: Decode::decode(d)?,
                two_phase: Decode::decode(d)?,
            }),
            9 => Ok(Self::Len {
                place: Decode::decode(d)?,
                borrows: Decode::decode(d)?,
            }),
            10 => Ok(Self::Repeat(Decode::decode(d)?, Decode::decode(d)?)),
            11 => Ok(Self::Unsize(Decode::decode(d)?, Decode::decode(d)?)),
            12 => Ok(Self::Subslice {
                slice: Decode::decode(d)?,
                start: Decode::decode(d)?,
                end: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for AggregateKind {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Tuple => {
                0u8.encode(e)?;
                Ok(())
            }
            Self::Array(v0) => {
                1u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Struct(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Union(v0, v1) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Variant(v0, v1) => {
                4u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::Closure => {
                5u8.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for AggregateKind {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Tuple),
            1 => Ok(Self::Array(Decode::decode(d)?)),
            2 => Ok(Self::Struct(Decode::decode(d)?)),
            3 => Ok(Self::Union(Decode::decode(d)?, Decode::decode(d)?)),
            4 => Ok(Self::Variant(Decode::decode(d)?, Decode::decode(d)?)),
            5 => Ok(Self::Closure),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for Operand {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Copy(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Move(v0) => {
                1u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Const(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for Operand {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Copy(Decode::decode(d)?)),
            1 => Ok(Self::Move(Decode::decode(d)?)),
            2 => Ok(Self::Const(Decode::decode(d)?)),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for Constant {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Float { bits, ty } => {
                0u8.encode(e)?;
                bits.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Int { bits, ty } => {
                1u8.encode(e)?;
                bits.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Bool(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Char(v0) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Unit => {
                4u8.encode(e)?;
                Ok(())
            }
            Self::FnItem(v0) => {
                5u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::CStr(v0) => {
                6u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Item { id, args, ty } => {
                7u8.encode(e)?;
                id.encode(e)?;
                args.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Fn { function, args, ty } => {
                8u8.encode(e)?;
                function.encode(e)?;
                args.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Static { id, ty } => {
                9u8.encode(e)?;
                id.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Inline { index, ty } => {
                13u8.encode(e)?;
                index.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Promoted { index, ty } => {
                10u8.encode(e)?;
                index.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::TyConst { value, ty } => {
                11u8.encode(e)?;
                value.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::ItemRef { id, args, ty } => {
                12u8.encode(e)?;
                id.encode(e)?;
                args.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for Constant {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Float {
                bits: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            1 => Ok(Self::Int {
                bits: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            2 => Ok(Self::Bool(Decode::decode(d)?)),
            3 => Ok(Self::Char(Decode::decode(d)?)),
            4 => Ok(Self::Unit),
            5 => Ok(Self::FnItem(Decode::decode(d)?)),
            6 => Ok(Self::CStr(Decode::decode(d)?)),
            7 => Ok(Self::Item {
                id: Decode::decode(d)?,
                args: Ty::list(&Vec::<Ty>::decode(d)?),
                ty: Decode::decode(d)?,
            }),
            8 => Ok(Self::Fn {
                function: Decode::decode(d)?,
                args: Ty::list(&Vec::<Ty>::decode(d)?),
                ty: Decode::decode(d)?,
            }),
            9 => Ok(Self::Static {
                id: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            10 => Ok(Self::Promoted {
                index: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            11 => Ok(Self::TyConst {
                value: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            12 => Ok(Self::ItemRef {
                id: Decode::decode(d)?,
                args: Ty::list(&Vec::<Ty>::decode(d)?),
                ty: Decode::decode(d)?,
            }),
            13 => Ok(Self::Inline {
                index: Decode::decode(d)?,
                ty: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for BinOp {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Add => {
                0u8.encode(e)?;
                Ok(())
            }
            Self::Sub => {
                1u8.encode(e)?;
                Ok(())
            }
            Self::Mul => {
                2u8.encode(e)?;
                Ok(())
            }
            Self::Div => {
                3u8.encode(e)?;
                Ok(())
            }
            Self::Rem => {
                4u8.encode(e)?;
                Ok(())
            }
            Self::Shl => {
                5u8.encode(e)?;
                Ok(())
            }
            Self::Shr => {
                6u8.encode(e)?;
                Ok(())
            }
            Self::BitAnd => {
                7u8.encode(e)?;
                Ok(())
            }
            Self::BitOr => {
                8u8.encode(e)?;
                Ok(())
            }
            Self::BitXor => {
                9u8.encode(e)?;
                Ok(())
            }
            Self::Eq => {
                10u8.encode(e)?;
                Ok(())
            }
            Self::Ne => {
                11u8.encode(e)?;
                Ok(())
            }
            Self::Lt => {
                12u8.encode(e)?;
                Ok(())
            }
            Self::Le => {
                13u8.encode(e)?;
                Ok(())
            }
            Self::Gt => {
                14u8.encode(e)?;
                Ok(())
            }
            Self::Ge => {
                15u8.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for BinOp {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Add),
            1 => Ok(Self::Sub),
            2 => Ok(Self::Mul),
            3 => Ok(Self::Div),
            4 => Ok(Self::Rem),
            5 => Ok(Self::Shl),
            6 => Ok(Self::Shr),
            7 => Ok(Self::BitAnd),
            8 => Ok(Self::BitOr),
            9 => Ok(Self::BitXor),
            10 => Ok(Self::Eq),
            11 => Ok(Self::Ne),
            12 => Ok(Self::Lt),
            13 => Ok(Self::Le),
            14 => Ok(Self::Gt),
            15 => Ok(Self::Ge),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for UnOp {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Neg => {
                0u8.encode(e)?;
                Ok(())
            }
            Self::Not => {
                1u8.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for UnOp {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Neg),
            1 => Ok(Self::Not),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
// Tag 255 extends a terminator without changing abort-mode metadata bytes.
const UNWIND_TERMINATOR: u8 = 255;

impl Encode for Terminator {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| {
            if self.unwind != UnwindAction::Unreachable {
                UNWIND_TERMINATOR.encode(e)?;
                match self.unwind {
                    UnwindAction::Unreachable => unreachable!("handled above"),
                    UnwindAction::Continue => 0u8.encode(e)?,
                    UnwindAction::Cleanup(block) => {
                        1u8.encode(e)?;
                        block.encode(e)?;
                    }
                    UnwindAction::Terminate => 2u8.encode(e)?,
                }
            }
            self.kind.encode(e)?;
            self.range.encode(e)
        })
    }
}
impl Decode for Terminator {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| {
            let tag = u8::decode(d)?;
            let (unwind, kind) = if tag == UNWIND_TERMINATOR {
                let unwind = match u8::decode(d)? {
                    0 => UnwindAction::Continue,
                    1 => UnwindAction::Cleanup(Decode::decode(d)?),
                    2 => UnwindAction::Terminate,
                    _ => return Err(Error::new("invalid MIR unwind action")),
                };
                (unwind, TerminatorKind::decode(d)?)
            } else {
                (
                    UnwindAction::Unreachable,
                    d.nested(|d| TerminatorKind::decode_tag(tag, d))?,
                )
            };
            Ok(Self {
                kind,
                unwind,
                range: Decode::decode(d)?,
            })
        })
    }
}

impl Encode for TerminatorKind {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Goto(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::SwitchInt {
                discr,
                targets,
                otherwise,
                variants,
            } => {
                1u8.encode(e)?;
                discr.encode(e)?;
                targets.encode(e)?;
                otherwise.encode(e)?;
                variants.encode(e)?;
                Ok(())
            }
            Self::Call {
                func,
                generic_args,
                args,
                dest,
                target,
            } => {
                2u8.encode(e)?;
                func.encode(e)?;
                generic_args.encode(e)?;
                args.encode(e)?;
                dest.encode(e)?;
                target.encode(e)?;
                Ok(())
            }
            Self::CallIndirect {
                callee,
                args,
                dest,
                target,
            } => {
                3u8.encode(e)?;
                callee.encode(e)?;
                args.encode(e)?;
                dest.encode(e)?;
                target.encode(e)?;
                Ok(())
            }
            Self::Drop { place, target } => {
                4u8.encode(e)?;
                place.encode(e)?;
                target.encode(e)?;
                Ok(())
            }
            Self::Assert {
                cond,
                expected,
                msg,
                target,
            } => {
                5u8.encode(e)?;
                cond.encode(e)?;
                expected.encode(e)?;
                msg.encode(e)?;
                target.encode(e)?;
                Ok(())
            }
            Self::Return => {
                6u8.encode(e)?;
                Ok(())
            }
            Self::Unreachable => {
                7u8.encode(e)?;
                Ok(())
            }
            Self::UnwindResume => {
                8u8.encode(e)?;
                Ok(())
            }
            Self::UnwindTerminate => {
                9u8.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for TerminatorKind {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| {
            let tag = u8::decode(d)?;
            Self::decode_tag(tag, d)
        })
    }
}
impl TerminatorKind {
    fn decode_tag(tag: u8, d: &mut Decoder<'_>) -> Result<Self, Error> {
        match tag {
            0 => Ok(Self::Goto(Decode::decode(d)?)),
            1 => Ok(Self::SwitchInt {
                discr: Decode::decode(d)?,
                targets: Decode::decode(d)?,
                otherwise: Decode::decode(d)?,
                variants: Decode::decode(d)?,
            }),
            2 => Ok(Self::Call {
                func: Decode::decode(d)?,
                generic_args: Ty::list(&Vec::<Ty>::decode(d)?),
                args: Decode::decode(d)?,
                dest: Decode::decode(d)?,
                target: Decode::decode(d)?,
            }),
            3 => Ok(Self::CallIndirect {
                callee: Decode::decode(d)?,
                args: Decode::decode(d)?,
                dest: Decode::decode(d)?,
                target: Decode::decode(d)?,
            }),
            4 => Ok(Self::Drop {
                place: Decode::decode(d)?,
                target: Decode::decode(d)?,
            }),
            5 => Ok(Self::Assert {
                cond: Decode::decode(d)?,
                expected: Decode::decode(d)?,
                msg: Decode::decode(d)?,
                target: Decode::decode(d)?,
            }),
            6 => Ok(Self::Return),
            7 => Ok(Self::Unreachable),
            8 => Ok(Self::UnwindResume),
            9 => Ok(Self::UnwindTerminate),
            _ => Err(Error::new("invalid MIR metadata tag")),
        }
    }
}
impl Encode for AssertMessage {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::DivisionByZero(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::RemainderByZero(v0) => {
                1u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::DivisionOverflow(v0, v1) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::RemainderOverflow(v0, v1) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                v1.encode(e)?;
                Ok(())
            }
            Self::BoundsCheck { len, index } => {
                4u8.encode(e)?;
                len.encode(e)?;
                index.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for AssertMessage {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::DivisionByZero(Decode::decode(d)?)),
            1 => Ok(Self::RemainderByZero(Decode::decode(d)?)),
            2 => Ok(Self::DivisionOverflow(
                Decode::decode(d)?,
                Decode::decode(d)?,
            )),
            3 => Ok(Self::RemainderOverflow(
                Decode::decode(d)?,
                Decode::decode(d)?,
            )),
            4 => Ok(Self::BoundsCheck {
                len: Decode::decode(d)?,
                index: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}
impl Encode for Value {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        allocations::value_height(self, e, 0)?;
        e.nested(|e| match self {
            Self::Union { field, value } => {
                15u8.encode(e)?;
                field.encode(e)?;
                allocations::encode_value(value, e)
            }
            Self::UnionBytes(bytes) => {
                17u8.encode(e)?;
                bytes.as_ref().encode(e)
            }
            Self::Memory { ty, bytes } => {
                if bytes.has_partial_pointers() {
                    return Err(Error::new(
                        "encountered partial pointer in final value of constant",
                    ));
                }
                if bytes.is_paged() {
                    19u8.encode(e)?;
                    ty.encode(e)?;
                    bytes.byte_len().encode(e)?;
                    bytes.paged_default().encode(e)?;
                    bytes.paged_page_count().encode(e)?;
                    bytes.visit_paged_pages(|index, data, initialized| {
                        index.encode(e)?;
                        data.encode(e)?;
                        initialized.encode(e)?;
                        Ok::<_, Error>(())
                    })?;
                } else {
                    18u8.encode(e)?;
                    ty.encode(e)?;
                    bytes.data().as_ref().encode(e)?;
                    bytes.initialized_bits().as_ref().encode(e)?;
                }
                bytes.relocations.len().encode(e)?;
                for (&offset, pointer) in &bytes.relocations {
                    offset.encode(e)?;
                    pointer.ty.encode(e)?;
                    pointer.size.encode(e)?;
                    allocations::encode_value(&pointer.value, e)?;
                }
                Ok(())
            }
            Self::Float { bits, ty } => {
                0u8.encode(e)?;
                bits.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Int { bits, ty } => {
                1u8.encode(e)?;
                bits.encode(e)?;
                ty.encode(e)?;
                Ok(())
            }
            Self::Bool(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Function(v0) => {
                3u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::RawAddr(v0) => {
                4u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::DynPointer {
                pointer,
                concrete,
                object,
                mutable,
            } => {
                5u8.encode(e)?;
                allocations::encode_value(pointer, e)?;
                concrete.encode(e)?;
                object.encode(e)?;
                mutable.encode(e)?;
                Ok(())
            }
            Self::Aggregate(v0) => {
                6u8.encode(e)?;
                allocations::encode_fields(v0, e)?;
                Ok(())
            }
            Self::Variant {
                strukt,
                index,
                fields,
            } => {
                7u8.encode(e)?;
                strukt.encode(e)?;
                index.encode(e)?;
                allocations::encode_fields(fields, e)?;
                Ok(())
            }
            Self::Static(v0) => {
                8u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::StaticPart { id, path } => {
                9u8.encode(e)?;
                id.encode(e)?;
                path.as_ref().encode(e)?;
                Ok(())
            }
            Self::Ref(v0) => {
                10u8.encode(e)?;
                allocations::encode_value(v0, e)?;
                Ok(())
            }
            Self::InteriorRef(v0) => {
                11u8.encode(e)?;
                allocations::encode_value(v0, e)?;
                Ok(())
            }
            Self::PointerView {
                pointer,
                source,
                target,
            } => {
                12u8.encode(e)?;
                allocations::encode_value(pointer, e)?;
                source.encode(e)?;
                target.encode(e)?;
                Ok(())
            }
            Self::PointerOffset {
                pointer,
                source,
                offset,
                target,
                len,
            } => {
                13u8.encode(e)?;
                allocations::encode_value(pointer, e)?;
                source.encode(e)?;
                offset.encode(e)?;
                target.encode(e)?;
                len.encode(e)?;
                Ok(())
            }
            Self::Uninit(ty) => {
                14u8.encode(e)?;
                ty.encode(e)
            }
            Self::ByteFill { ty, byte } => {
                16u8.encode(e)?;
                ty.encode(e)?;
                byte.encode(e)
            }
            Self::FramePointer { .. } => Err(Error::new("frame-local value cannot be serialized")),
        })
    }
}
impl Decode for Value {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| {
            let value = match u8::decode(d)? {
                15 => Ok(Self::Union {
                    field: Decode::decode(d)?,
                    value: allocations::decode_value(d)?,
                }),
                0 => Ok(Self::Float {
                    bits: Decode::decode(d)?,
                    ty: Decode::decode(d)?,
                }),
                1 => Ok(Self::Int {
                    bits: Decode::decode(d)?,
                    ty: Decode::decode(d)?,
                }),
                2 => Ok(Self::Bool(Decode::decode(d)?)),
                3 => Ok(Self::Function(Decode::decode(d)?)),
                4 => Ok(Self::RawAddr(Decode::decode(d)?)),
                5 => Ok(Self::DynPointer {
                    pointer: allocations::decode_value(d)?,
                    concrete: Decode::decode(d)?,
                    object: Decode::decode(d)?,
                    mutable: Decode::decode(d)?,
                }),
                6 => Ok(Self::Aggregate(allocations::decode_fields(d)?)),
                7 => Ok(Self::Variant {
                    strukt: Decode::decode(d)?,
                    index: Decode::decode(d)?,
                    fields: allocations::decode_fields(d)?,
                }),
                8 => Ok(Self::Static(Decode::decode(d)?)),
                9 => Ok(Self::StaticPart {
                    id: Decode::decode(d)?,
                    path: Vec::<StaticProjection>::decode(d)?.into(),
                }),
                10 => Ok(Self::Ref(allocations::decode_value(d)?)),
                11 => Ok(Self::InteriorRef(allocations::decode_value(d)?)),
                12 => Ok(Self::PointerView {
                    pointer: allocations::decode_value(d)?,
                    source: Decode::decode(d)?,
                    target: Decode::decode(d)?,
                }),
                13 => Ok(Self::PointerOffset {
                    pointer: allocations::decode_value(d)?,
                    source: Decode::decode(d)?,
                    offset: Decode::decode(d)?,
                    target: Decode::decode(d)?,
                    len: Decode::decode(d)?,
                }),
                14 => Ok(Self::Uninit(Decode::decode(d)?)),
                16 => Ok(Self::ByteFill {
                    ty: Decode::decode(d)?,
                    byte: Decode::decode(d)?,
                }),
                17 => Ok(Self::UnionBytes(Vec::<u8>::decode(d)?.into())),
                18 => {
                    let ty = Ty::decode(d)?;
                    let data = Vec::<u8>::decode(d)?;
                    let initialized = Vec::<bool>::decode(d)?;
                    let count = usize::decode(d)?;
                    if data.len() != initialized.len() || count > data.len() {
                        return Err(Error::new("invalid constant memory size"));
                    }
                    let mut relocations = std::collections::BTreeMap::new();
                    let mut end = 0;
                    for _ in 0..count {
                        let offset = u64::decode(d)?;
                        let ty = Ty::decode(d)?;
                        let size = u64::decode(d)?;
                        if offset < end || size == 0 {
                            return Err(Error::new("invalid constant memory relocation"));
                        }
                        end = offset
                            .checked_add(size)
                            .filter(|&end| end <= data.len() as u64)
                            .ok_or_else(|| Error::new("invalid constant memory relocation"))?;
                        let value = allocations::decode_value(d)?;
                        relocations.insert(
                            offset,
                            crate::eval::bytes::Relocation {
                                value,
                                ty,
                                size,
                                part_start: 0,
                                part_len: size,
                            },
                        );
                    }
                    Ok(Self::Memory {
                        ty,
                        bytes: Arc::new(crate::eval::Bytes::from_parts(
                            smallvec::SmallVec::from_vec(data),
                            smallvec::SmallVec::from_vec(initialized),
                            relocations,
                        )),
                    })
                }
                19 => {
                    let ty = Ty::decode(d)?;
                    let byte_len = u64::decode(d)?;
                    let default = Option::<u8>::decode(d)?;
                    let page_count = d.length()?;
                    let page_size = crate::eval::Bytes::PAGE_SIZE as u64;
                    let max_pages = byte_len.div_ceil(page_size);
                    if page_count as u64 > max_pages {
                        return Err(Error::new("invalid constant memory page count"));
                    }
                    let mut pages = Vec::with_capacity(page_count);
                    let mut previous: Option<u64> = None;
                    for _ in 0..page_count {
                        let index = u64::decode(d)?;
                        if index >= max_pages || previous.is_some_and(|prev| index <= prev) {
                            return Err(Error::new("invalid constant memory page index"));
                        }
                        let expected_len = (byte_len - index * page_size).min(page_size) as usize;
                        let data = Vec::<u8>::decode(d)?;
                        let initialized = Vec::<bool>::decode(d)?;
                        if data.len() != expected_len || initialized.len() != expected_len {
                            return Err(Error::new("invalid constant memory page size"));
                        }
                        pages.push((index, data, initialized));
                        previous = Some(index);
                    }
                    let count = d.length()?;
                    if count as u64 > byte_len {
                        return Err(Error::new("invalid constant memory size"));
                    }
                    let mut relocations = std::collections::BTreeMap::new();
                    let mut end = 0;
                    for _ in 0..count {
                        let offset = u64::decode(d)?;
                        let ty = Ty::decode(d)?;
                        let size = u64::decode(d)?;
                        if offset < end || size == 0 {
                            return Err(Error::new("invalid constant memory relocation"));
                        }
                        end = offset
                            .checked_add(size)
                            .filter(|&end| end <= byte_len)
                            .ok_or_else(|| Error::new("invalid constant memory relocation"))?;
                        let value = allocations::decode_value(d)?;
                        relocations.insert(
                            offset,
                            crate::eval::bytes::Relocation {
                                value,
                                ty,
                                size,
                                part_start: 0,
                                part_len: size,
                            },
                        );
                    }
                    Ok(Self::Memory {
                        ty,
                        bytes: Arc::new(crate::eval::Bytes::from_paged_parts(
                            byte_len,
                            default,
                            pages,
                            relocations,
                        )),
                    })
                }
                _ => Err(Error::new("invalid MIR metadata tag")),
            }?;
            allocations::decoded_height(&value, d)?;
            Ok(value)
        })
    }
}
impl Encode for StaticProjection {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.nested(|e| match self {
            Self::Field(v0) => {
                0u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Index(v0) => {
                1u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Downcast(v0) => {
                2u8.encode(e)?;
                v0.encode(e)?;
                Ok(())
            }
            Self::Subslice { from, len } => {
                3u8.encode(e)?;
                from.encode(e)?;
                len.encode(e)?;
                Ok(())
            }
        })
    }
}
impl Decode for StaticProjection {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| match u8::decode(d)? {
            0 => Ok(Self::Field(Decode::decode(d)?)),
            1 => Ok(Self::Index(Decode::decode(d)?)),
            2 => Ok(Self::Downcast(Decode::decode(d)?)),
            3 => Ok(Self::Subslice {
                from: Decode::decode(d)?,
                len: Decode::decode(d)?,
            }),
            _ => Err(Error::new("invalid MIR metadata tag")),
        })
    }
}

impl Encode for Projection {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        self.as_ref().encode(e)
    }
}
impl Decode for Projection {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        Ok(Vec::<ProjectionElem>::decode(d)?.into())
    }
}

fn encode_arena<T: Encode>(arena: &Arena<T>, e: &mut Encoder) -> Result<(), Error> {
    e.nested(|e| {
        arena.len().encode(e)?;
        for value in arena.values() {
            value.encode(e)?;
        }
        Ok(())
    })
}
fn decode_arena<T: Decode>(d: &mut Decoder<'_>) -> Result<Arena<T>, Error> {
    let count = d.length()?;
    d.nested(|d| {
        let mut arena = Arena::new();
        for _ in 0..count {
            arena.alloc(T::decode(d)?);
        }
        Ok(arena)
    })
}
fn encode_map<K: FlibItem, V: Encode>(map: &ArenaMap<K, V>, e: &mut Encoder) -> Result<(), Error> {
    e.nested(|e| {
        let entries: Vec<_> = map.iter().collect();
        entries.len().encode(e)?;
        for (key, value) in entries {
            key.encode(e)?;
            value.encode(e)?;
        }
        Ok(())
    })
}
fn decode_map<K: FlibItem, V: Decode>(d: &mut Decoder<'_>) -> Result<ArenaMap<K, V>, Error> {
    let n = d.length()?;
    decode_map_entries(d, n)
}

fn decode_map_entries<K: FlibItem, V: Decode>(
    d: &mut Decoder<'_>,
    n: usize,
) -> Result<ArenaMap<K, V>, Error> {
    let mut map = ArenaMap::new();
    for _ in 0..n {
        let key = decode_map_key::<K>(d)?;
        if map.get(key).is_some() {
            return Err(Error::new("duplicate MIR entry"));
        }
        map.insert(key, V::decode(d)?);
    }
    Ok(map)
}

fn decode_map_key<K: FlibItem>(d: &mut Decoder<'_>) -> Result<Idx<K>, Error> {
    let key = Idx::<K>::decode(d)?;
    if K::REMAP && d.ids.is_strict() && !d.ids.contains_owned(K::KIND, key.into_raw()) {
        return Err(Error::new("MIR entry belongs to another crate"));
    }
    Ok(key)
}

pub(super) fn encode_stripped_body(body: &Body, e: &mut Encoder) -> Result<(), Error> {
    encode_body(body, e, true)
}

fn encode_body(body: &Body, e: &mut Encoder, strip_borrowck: bool) -> Result<(), Error> {
    e.nested(|e| {
        if !body.bugs.is_empty() || !body.init_errors.is_empty() {
            return Err(Error::new("cannot serialize unchecked MIR"));
        }
        encode_arena(&body.locals, e)?;
        if strip_borrowck {
            0usize.encode(e)?;
            0usize.encode(e)?;
            0usize.encode(e)?;
            0usize.encode(e)?;
        } else {
            body.region_annotations.encode(e)?;
            body.region_relations.encode(e)?;
            encode_map(&body.call_regions, e)?;
            encode_map(&body.operand_type_args, e)?;
        }
        encode_arena(&body.blocks, e)?;
        body.param_count.encode(e)?;
        body.c_strings.encode(e)?;
        body.in_core.encode(e)?;
        body.inherits_overflow_checks.encode(e)?;
        if strip_borrowck {
            0usize.encode(e)?;
        } else {
            body.live_drops.encode(e)?;
        }
        body.upvars.encode(e)?;
        if strip_borrowck {
            0usize.encode(e)?;
        } else {
            body.capture_uses.encode(e)?;
        }
        body.owner.encode(e)?;
        body.constant_owner.encode(e)?;
        body.promoted.encode(e)?;
        if strip_borrowck {
            body.inline_constants.len().encode(e)?;
            for inner in &body.inline_constants {
                encode_body(inner, e, true)?;
            }
        } else {
            body.inline_constants.encode(e)?;
        }
        let mut spans: Vec<_> = body
            .fn_spans
            .iter()
            .map(|(&block, &offset)| (block, TextRange::empty(offset)))
            .collect();
        spans.sort_by_key(|(key, _)| key.into_raw());
        spans.encode(e)
    })
}

impl Encode for Body {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        encode_body(self, e, false)
    }
}
impl Decode for Body {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        d.nested(|d| {
            let locals = decode_arena(d)?;
            let region_annotations = Decode::decode(d)?;
            let region_relations = Decode::decode(d)?;
            let call_rows = Vec::<(BasicBlock, flux_ty::regions::TypeArgRegions)>::decode(d)?;
            let reification_rows = Vec::<(Local, flux_ty::regions::TypeArgRegions)>::decode(d)?;
            let mut body = Self {
                locals,
                region_annotations,
                region_relations,
                call_regions: ArenaMap::new(),
                item_callees: Default::default(),
                item_reifications: Default::default(),
                operand_type_args: ArenaMap::new(),
                blocks: decode_arena(d)?,
                param_count: Decode::decode(d)?,
                c_strings: Decode::decode(d)?,
                in_core: Decode::decode(d)?,
                inherits_overflow_checks: Decode::decode(d)?,
                live_drops: Decode::decode(d)?,
                upvars: Decode::decode(d)?,
                capture_uses: Decode::decode(d)?,
                owner: Decode::decode(d)?,
                constant_owner: Decode::decode(d)?,
                promoted: Decode::decode(d)?,
                inline_constants: Decode::decode(d)?,
                fn_spans: Default::default(),
                init_errors: Vec::new(),
                bugs: Vec::new(),
            };
            for (block, regions) in call_rows {
                if block.index() >= body.blocks.len() {
                    return Err(Error::new("invalid MIR call region block"));
                }
                if body.call_regions.insert(block, regions).is_some() {
                    return Err(Error::new("duplicate MIR call region block"));
                }
            }
            for (local, rows) in reification_rows {
                if local.index() >= body.locals.len() {
                    return Err(Error::new("invalid MIR reification local"));
                }
                if body.operand_type_args.insert(local, rows).is_some() {
                    return Err(Error::new("duplicate MIR reification local"));
                }
            }
            for (block, range) in Vec::<(BasicBlock, TextRange)>::decode(d)? {
                if !range.is_empty() {
                    return Err(Error::new("invalid MIR call position"));
                }
                let span = range.start();
                if block.index() >= body.blocks.len() {
                    return Err(Error::new("invalid MIR span block"));
                }
                if body.fn_spans.insert(block, span).is_some() {
                    return Err(Error::new("duplicate MIR span block"));
                }
            }
            validate_body_indices(&body)?;
            Ok(body)
        })
    }
}

fn validate_body_indices(body: &Body) -> Result<(), Error> {
    if body.has_unwind() && !crate::validate::unwind_errors(body).is_empty() {
        return Err(Error::new("invalid MIR unwind structure"));
    }
    if body.locals.is_empty() || body.blocks.is_empty() || body.param_count >= body.locals.len() {
        return Err(Error::new("invalid MIR body shape"));
    }
    let local = |l: Local| -> Result<(), Error> {
        if l.index() >= body.locals.len() {
            Err(Error::new("invalid MIR local reference"))
        } else {
            Ok(())
        }
    };
    let place = |p: &Place| -> Result<(), Error> {
        local(p.local)?;
        for index in p.index_locals() {
            local(index)?;
        }
        Ok(())
    };
    let operand = |o: &Operand| -> Result<(), Error> {
        match o {
            Operand::Copy(p) | Operand::Move(p) => place(p),
            Operand::Const(Constant::CStr(i)) if *i as usize >= body.c_strings.len() => {
                Err(Error::new("invalid MIR string reference"))
            }
            Operand::Const(Constant::Inline { index, .. })
                if *index as usize >= body.inline_constants.len() =>
            {
                Err(Error::new("invalid MIR inline constant reference"))
            }
            Operand::Const(Constant::Promoted { index, .. })
                if *index as usize >= body.promoted.len() =>
            {
                Err(Error::new("invalid MIR promotion reference"))
            }
            _ => Ok(()),
        }
    };
    for (l, _, _) in &body.region_annotations {
        local(*l)?;
    }
    for (a, b, _, _) in &body.region_relations {
        place(a)?;
        place(b)?;
    }
    for capture in &body.capture_uses {
        local(capture.local)?;
    }
    for block in body.blocks.values() {
        if block
            .terminator
            .successors()
            .any(|b| b.index() >= body.blocks.len())
        {
            return Err(Error::new("invalid MIR block reference"));
        }
        for statement in &block.statements {
            match &statement.kind {
                StatementKind::Assign(p, r) => {
                    place(p)?;
                    match r {
                        Rvalue::OffsetOf(..) => {}
                        Rvalue::Use(o)
                        | Rvalue::UnaryOp(_, o)
                        | Rvalue::Cast(o, _)
                        | Rvalue::Repeat(o, _)
                        | Rvalue::Unsize(o, _) => operand(o)?,
                        Rvalue::WithAddr(a, b) | Rvalue::BinaryOp(_, a, b) => {
                            operand(a)?;
                            operand(b)?;
                        }
                        Rvalue::InlineAsm { inputs, .. } | Rvalue::Aggregate(_, inputs) => {
                            for o in inputs {
                                operand(o)?;
                            }
                        }
                        Rvalue::Discriminant(p)
                        | Rvalue::DiscriminantForDrop(p)
                        | Rvalue::Ref { place: p, .. }
                        | Rvalue::Len { place: p, .. } => place(p)?,
                        Rvalue::Subslice { slice, start, end } => {
                            operand(slice)?;
                            operand(start)?;
                            operand(end)?;
                        }
                    }
                }
                StatementKind::PlaceMention(p) => place(p)?,
                StatementKind::StorageDead(l) => local(*l)?,
            }
        }
        match &block.terminator.kind {
            TerminatorKind::SwitchInt { discr, .. } => operand(discr)?,
            TerminatorKind::Call { args, dest, .. } => {
                for o in args {
                    operand(o)?;
                }
                place(dest)?;
            }
            TerminatorKind::CallIndirect {
                callee, args, dest, ..
            } => {
                operand(callee)?;
                for o in args {
                    operand(o)?;
                }
                place(dest)?;
            }
            TerminatorKind::Drop { place: p, .. } => place(p)?,
            TerminatorKind::Assert { cond, msg, .. } => {
                operand(cond)?;
                match msg {
                    AssertMessage::DivisionByZero(a) | AssertMessage::RemainderByZero(a) => {
                        operand(a)?
                    }
                    AssertMessage::DivisionOverflow(a, b)
                    | AssertMessage::RemainderOverflow(a, b)
                    | AssertMessage::BoundsCheck { len: a, index: b } => {
                        operand(a)?;
                        operand(b)?;
                    }
                }
            }
            _ => {}
        }
    }
    if body.fn_spans.keys().any(|b| b.index() >= body.blocks.len())
        || body
            .call_regions
            .iter()
            .any(|(b, _)| b.index() >= body.blocks.len())
    {
        return Err(Error::new("invalid MIR block reference"));
    }
    if body
        .operand_type_args
        .iter()
        .any(|(local, _)| local.index() >= body.locals.len())
    {
        return Err(Error::new("invalid MIR reification local"));
    }
    Ok(())
}

/// The complete tables of the crates whose archived MIR is to be read. The
/// archives can then be decoded in any order, and on several threads.
#[derive(Clone, Copy)]
pub struct ArchiveTables<'a> {
    items: &'a flux_hir::ItemTree,
    sigs: &'a Signatures,
}

/// The MIR of one archive, which [`FileMir::append_archive`] adds to the MIR
/// of the archives before it.
#[derive(Debug)]
pub struct DecodedArchive {
    mir: FileMir,
    /// Constants for [`FileMir::validate_values`].
    values: Vec<flux_hir::ConstId>,
}

impl<'a> ArchiveTables<'a> {
    pub fn new(items: &'a flux_hir::ItemTree, sigs: &'a Signatures) -> Result<Self, Error> {
        boundary::variant_layouts(items, sigs)?;
        Ok(Self { items, sigs })
    }

    /// Decodes one archive's MIR, as [`FileMir::decode_flib_for_import`].
    pub fn decode(
        &self,
        panic_strategy: PanicStrategy,
        d: &mut Decoder<'_>,
        workers: usize,
        source: Option<DeferredFunctionSource<'_>>,
    ) -> Result<DecodedArchive, Error> {
        let mut mir = FileMir {
            panic_strategy,
            ..FileMir::default()
        };
        let values = mir.decode_archive(d, self.items, self.sigs, workers, source)?;
        Ok(DecodedArchive { mir, values })
    }
}

impl DecodedArchive {
    /// The archive's own bodies and constants.
    pub fn mir(&self) -> &FileMir {
        &self.mir
    }
}

/// Closures by owner, in the order of their index and kind. See
/// [`FileMir::owned_closures`].
pub struct OwnedClosures<'a>(
    rustc_hash::FxHashMap<flux_ty::ClosureOwner, Vec<(u32, flux_ty::ClosureKind, &'a Body)>>,
);

impl FileMir {
    /// Stores checked bodies and constants owned by the artifact's crate.
    pub fn encode_flib(&self, e: &mut Encoder) -> Result<(), Error> {
        self.encode_flib_records(e, None, None, None)
    }

    /// Stores large function tables in independently decodable chunks.
    pub fn encode_indexed_flib(&self, e: &mut Encoder) -> Result<(), Error> {
        self.encode_flib_records(e, Some(chunks::GroupSize::for_encoding()), None, None)
    }

    /// Stores crate MIR, using values in place of evaluated data initializers.
    pub fn encode_crate_flib(
        &self,
        e: &mut Encoder,
        indexed: bool,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
    ) -> Result<(), Error> {
        self.encode_flib_records(
            e,
            indexed.then(chunks::GroupSize::for_encoding),
            Some((items, sigs)),
            None,
        )
    }

    /// Encodes crate MIR and captures the independently decodable groups.
    pub fn encode_crate_flib_reusing(
        &self,
        e: &mut Encoder,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        previous: Option<FunctionGroupReuse<'_>>,
    ) -> Result<Option<EncodedFunctionGroups>, Error> {
        if let Some(previous) = &previous
            && previous.changed_closures.is_some()
        {
            // Reserve the previous section size plus room for small edits.
            e.reserve_bytes(previous.bytes.len().saturating_add(4096));
        }
        let mut recording = chunks::GroupRecording {
            previous,
            encoded: None,
        };
        self.encode_flib_records(
            e,
            Some(chunks::GroupSize::for_encoding()),
            Some((items, sigs)),
            Some(&mut recording),
        )?;
        Ok(recording.encoded)
    }

    /// Writes, for a hash, what other crates can instantiate: the bodies of
    /// the functions `keep` selects, the closures of the functions
    /// `keep_closures` selects, and constant initializers. With a library
    /// context, only hash the initializers retained in its archive.
    /// Always include constant closures and evaluated values.
    /// `positions` sets how a body's source positions are
    /// written, given the body and the function or constant that owns it.
    pub fn encode_interface(
        &self,
        e: &mut Encoder,
        keep: impl Fn(FunctionId) -> bool,
        keep_closures: impl Fn(FunctionId) -> bool,
        library: Option<(&flux_hir::ItemTree, &Signatures)>,
        positions: impl Fn(flux_ty::ClosureOwner, &Body) -> flux_hir::flib::Positions,
    ) -> Result<(), Error> {
        use flux_ty::ClosureOwner;
        self.check_encodable()?;
        self.panic_strategy.encode(e)?;
        let bodies: Vec<_> = self
            .bodies
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Function, id.into_raw()) && keep(*id))
            .collect();
        bodies.len().encode(e)?;
        for (id, body) in bodies {
            e.positions = positions(ClosureOwner::Function(id), body);
            id.encode(e)?;
            encode_stripped_body(body, e)?;
        }
        let owned = |e: &Encoder, owner: ClosureOwner| match owner {
            ClosureOwner::Function(f) => {
                e.ids.contains_owned(IdKind::Function, f.into_raw()) && keep_closures(f)
            }
            ClosureOwner::Const(c) => e.ids.contains_owned(IdKind::Const, c.into_raw()),
        };
        let mut closures: Vec<_> = self
            .closures
            .iter()
            .filter(|((id, _), _)| owned(e, id.owner))
            .collect();
        closures.sort_by_key(|((id, kind), _)| {
            (
                match id.owner {
                    ClosureOwner::Function(f) => (0, f.into_raw()),
                    ClosureOwner::Const(c) => (1, c.into_raw()),
                },
                id.index,
                *kind as u8,
            )
        });
        closures.len().encode(e)?;
        for (key, body) in closures {
            e.positions = positions(key.0.owner, body);
            key.encode(e)?;
            encode_stripped_body(body, e)?;
        }
        let consts = self.exported_initializers(e, library);
        consts.len().encode(e)?;
        for (id, body) in consts {
            e.positions = positions(ClosureOwner::Const(id), body);
            id.encode(e)?;
            encode_stripped_body(body, e)?;
        }
        e.positions = flux_hir::flib::Positions::Omitted;
        let values: Vec<_> = self
            .const_values
            .items
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Const, id.into_raw()))
            .collect();
        values::encode_interface(values, library.map(|(items, _)| items), e)?;
        let discriminants: Vec<_> = self
            .discriminants
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Struct, id.into_raw()))
            .collect();
        discriminants.len().encode(e)?;
        for (id, values) in discriminants {
            id.encode(e)?;
            values.encode(e)?;
        }
        Ok(())
    }

    /// The closures of the crate that `e` writes, by owner.
    pub fn owned_closures(&self, e: &Encoder) -> OwnedClosures<'_> {
        let mut closures = rustc_hash::FxHashMap::<_, Vec<_>>::default();
        for (&(id, kind), body) in &self.closures {
            let (item, raw) = match id.owner {
                flux_ty::ClosureOwner::Function(f) => (IdKind::Function, f.into_raw()),
                flux_ty::ClosureOwner::Const(c) => (IdKind::Const, c.into_raw()),
            };
            if e.ids.contains_owned(item, raw) {
                let owned = closures.entry(id.owner).or_default();
                owned.push((id.index, kind, body));
            }
        }
        for owned in closures.values_mut() {
            owned.sort_unstable_by_key(|&(index, kind, _)| (index, kind as u8));
        }
        OwnedClosures(closures)
    }

    /// Writes the closures of `owner`, for a hash.
    pub fn encode_closures(
        &self,
        owner: flux_ty::ClosureOwner,
        closures: &OwnedClosures<'_>,
        positions: impl Fn(&Body) -> flux_hir::flib::Positions,
        e: &mut Encoder,
    ) -> Result<(), Error> {
        let closures = closures.0.get(&owner).map_or(&[][..], Vec::as_slice);
        closures.len().encode(e)?;
        for &(index, kind, body) in closures {
            e.positions = positions(body);
            (index, kind).encode(e)?;
            encode_stripped_body(body, e)?;
        }
        Ok(())
    }

    /// Writes the body of a function, if it has one, for a hash.
    pub fn encode_function(
        &self,
        function: FunctionId,
        positions: impl Fn(&Body) -> flux_hir::flib::Positions,
        e: &mut Encoder,
    ) -> Result<(), Error> {
        let body = self.bodies.get(function);
        body.is_some().encode(e)?;
        body.map_or(Ok(()), |body| {
            e.positions = positions(body);
            encode_stripped_body(body, e)
        })
    }

    /// Writes the initializer and the value of a constant, for a hash.
    pub fn encode_constant(
        &self,
        (items, sigs): (&flux_hir::ItemTree, &Signatures),
        konst: flux_hir::ConstId,
        positions: impl Fn(&Body) -> flux_hir::flib::Positions,
        e: &mut Encoder,
    ) -> Result<(), Error> {
        let body =
            (self.consts.get(konst)).filter(|_| !self.has_exported_data_value(items, sigs, konst));
        body.is_some().encode(e)?;
        if let Some(body) = body {
            e.positions = positions(body);
            encode_stripped_body(body, e)?;
        }
        e.positions = flux_hir::flib::Positions::Omitted;
        let value = self.const_values.items.get(konst);
        let rows = value.into_iter().map(|value| (konst, value)).collect();
        values::encode_interface(rows, Some(items), e)
    }

    /// Reports whether an evaluated data value can stand in for its initializer.
    pub fn has_exported_data_value(
        &self,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        id: flux_hir::ConstId,
    ) -> bool {
        let data = &items.consts[id];
        // These items need no per-instance evaluation. The consumer uses the
        // checked value for constant evaluation and for emitting static data.
        if data.owner.is_some() || data.name.is_none() || !self.const_values.contains_item(id) {
            return false;
        }
        let Some(&ty) = sigs.consts.get(id) else {
            return false;
        };
        if ty.has_params() || ty.has_aliases() {
            return false;
        }
        match ty.kind() {
            TyKind::Array(..) => true,
            TyKind::Ref(_, referent) => {
                matches!(
                    referent.kind(),
                    TyKind::Array(..) | TyKind::Slice(_) | TyKind::Str
                )
            }
            _ => false,
        }
    }

    fn encode_flib_records(
        &self,
        e: &mut Encoder,
        group_size: Option<chunks::GroupSize>,
        crate_context: Option<(&flux_hir::ItemTree, &Signatures)>,
        mut recording: Option<&mut chunks::GroupRecording<'_>>,
    ) -> Result<(), Error> {
        self.check_encodable()?;
        let bodies: Vec<_> = self
            .bodies
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Function, id.into_raw()))
            .collect();
        let index_values = group_size.is_some() && crate_context.is_some();
        let group_size = group_size.filter(|_| bodies.len() >= chunks::MIN_INDEXED_FUNCTIONS);
        if let Some(size) = group_size {
            size.header().encode(e)?;
            self.panic_strategy.encode(e)?;
        } else if self.panic_strategy == PanicStrategy::Unwind {
            // A reserved count introduces strategy-tagged MIR. Abort keeps its
            // original byte stream; legacy decoders reject the reserved count.
            u32::MAX.encode(e)?;
            self.panic_strategy.encode(e)?;
        }
        bodies.len().encode(e)?;
        if let Some(size) = group_size {
            chunks::encode(&bodies, size, e, recording.as_deref_mut())?;
        } else {
            for (id, body) in bodies {
                id.encode(e)?;
                encode_stripped_body(body, e)?;
            }
        }
        self.encode_after_functions(e, index_values, crate_context, recording)
    }

    fn check_encodable(&self) -> Result<(), Error> {
        if !self.diagnostics.is_empty() || !self.bugs.is_empty() {
            return Err(Error::new("cannot serialize erroneous MIR"));
        }
        Ok(())
    }

    /// Stores closures, constants, values and discriminants.
    fn encode_after_functions(
        &self,
        e: &mut Encoder,
        index_values: bool,
        crate_context: Option<(&flux_hir::ItemTree, &Signatures)>,
        recording: Option<&mut chunks::GroupRecording<'_>>,
    ) -> Result<(), Error> {
        use chunks::EncodedTail;

        let (previous, mut groups) = recording.map_or((None, None), |recording| {
            (recording.previous.as_ref(), recording.encoded.as_mut())
        });
        // Independent function groups leave the parent's reference tables
        // untouched. The final records can start with the same empty tables.
        let prior = previous.and_then(|previous| {
            Some((
                previous.bytes,
                previous.groups.tail.as_ref()?,
                previous.changed_closures?,
            ))
        });
        if let (Some(groups), Some((bytes, EncodedTail::Serial(tail), changed))) =
            (groups.as_mut(), prior)
            && changed.is_empty()
        {
            groups.tail = Some(EncodedTail::Serial(e.copy_record_group(bytes, tail)?));
            groups.reused_tail = true;
            return Ok(());
        }
        let mut closures: Vec<_> = self
            .closures
            .iter()
            .filter(|((id, _), _)| match id.owner {
                flux_ty::ClosureOwner::Function(f) => {
                    e.ids.contains_owned(IdKind::Function, f.into_raw())
                }
                flux_ty::ClosureOwner::Const(c) => {
                    e.ids.contains_owned(IdKind::Const, c.into_raw())
                }
            })
            .collect();
        closures.sort_by_key(|((id, kind), _)| {
            (
                match id.owner {
                    flux_ty::ClosureOwner::Function(f) => (0, f.into_raw()),
                    flux_ty::ClosureOwner::Const(c) => (1, c.into_raw()),
                },
                id.index,
                match kind {
                    ClosureKind::Fn => 0,
                    ClosureKind::FnMut => 1,
                    ClosureKind::FnOnce => 2,
                },
            )
        });
        let encode_constants =
            |e: &mut Encoder| self.encode_constants(e, index_values, crate_context);
        if index_values && closures.len() >= closures::MIN_INDEXED_CLOSURES {
            let Some(groups) = groups else {
                closures::encode(e, &closures, None, crate_context.map(|(items, _)| items))?;
                return encode_constants(e);
            };
            let mut recording = closures::Recording::default();
            let old_constants = match prior {
                Some((
                    bytes,
                    EncodedTail::Indexed {
                        closures,
                        constants,
                    },
                    changed,
                )) => {
                    recording.previous = Some(closures::Reuse {
                        bytes,
                        encoded: closures,
                        changed,
                    });
                    Some((bytes, constants))
                }
                _ => None,
            };
            closures::encode(
                e,
                &closures,
                Some(&mut recording),
                crate_context.map(|(items, _)| items),
            )?;
            // Indexed closures also leave the parent's reference tables
            // untouched. Their contents cannot affect the constant records.
            let constants = match old_constants {
                Some((bytes, constants)) => e.copy_record_group(bytes, constants)?,
                None => e.record_tail(encode_constants)?,
            };
            groups.reused_tail = old_constants.is_some();
            groups.tail = recording.encoded.map(|closures| EncodedTail::Indexed {
                closures,
                constants,
            });
            return Ok(());
        }
        let serial = |e: &mut Encoder| {
            closures.len().encode(e)?;
            for (key, body) in closures {
                key.encode(e)?;
                encode_stripped_body(body, e)?;
            }
            encode_constants(e)
        };
        if let Some(groups) = groups {
            groups.tail = Some(EncodedTail::Serial(e.record_tail(serial)?));
            Ok(())
        } else {
            serial(e)
        }
    }

    fn exported_initializers(
        &self,
        e: &Encoder,
        crate_context: Option<(&flux_hir::ItemTree, &Signatures)>,
    ) -> Vec<(flux_hir::ConstId, &Body)> {
        self.consts
            .iter()
            .filter(|(id, _)| {
                e.ids.contains_owned(IdKind::Const, id.into_raw())
                    && !crate_context
                        .is_some_and(|(items, sigs)| self.has_exported_data_value(items, sigs, *id))
            })
            .collect()
    }

    fn encode_constants(
        &self,
        e: &mut Encoder,
        index_values: bool,
        crate_context: Option<(&flux_hir::ItemTree, &Signatures)>,
    ) -> Result<(), Error> {
        let consts = self.exported_initializers(e, crate_context);
        consts.len().encode(e)?;
        for (id, body) in consts {
            id.encode(e)?;
            encode_stripped_body(body, e)?;
        }
        let mut values: Vec<_> = self
            .const_values
            .items
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Const, id.into_raw()))
            .collect();
        let tables = if let Some((items, _)) = crate_context.filter(|_| index_values) {
            values::partition(&mut values, items)
        } else {
            Default::default()
        };
        if !tables.is_empty() {
            values::HEADER.encode(e)?;
        }
        values.len().encode(e)?;
        for (id, value) in values {
            id.encode(e)?;
            value.encode(e)?;
        }
        if !tables.is_empty() {
            values::encode_groups(&tables, e)?;
        }
        // Instance caches are recomputed from serialized constant MIR, not persisted.
        let discriminants: Vec<_> = self
            .discriminants
            .iter()
            .filter(|(id, _)| e.ids.contains_owned(IdKind::Struct, id.into_raw()))
            .collect();
        discriminants.len().encode(e)?;
        for (id, values) in discriminants {
            id.encode(e)?;
            values.encode(e)?;
        }
        Ok(())
    }

    /// Adds decoded MIR to a staged compilation without lowering dependency source.
    pub fn decode_flib_into(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
    ) -> Result<(), Error> {
        self.decode_flib_with_workers(d, items, sigs, 1)
    }

    /// Loads checked MIR using up to the caller's reserved worker capacity.
    pub fn decode_flib_with_workers(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        workers: usize,
    ) -> Result<(), Error> {
        self.decode_flib_for_import(d, items, sigs, workers, None)
    }

    /// Loads checked MIR and retains the index for package-managed functions.
    pub fn decode_flib_for_import(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        workers: usize,
        source: Option<DeferredFunctionSource<'_>>,
    ) -> Result<(), Error> {
        boundary::variant_layouts(items, sigs)?;
        let values = self.decode_archive(d, items, sigs, workers, source)?;
        self.validate_values(&values, items, sigs)
    }

    /// Reads one archive's MIR. The caller has checked the variant layouts of
    /// `sigs`, and must validate the constants returned once the enum
    /// discriminants of the archives before this one are here.
    fn decode_archive(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        workers: usize,
        source: Option<DeferredFunctionSource<'_>>,
    ) -> Result<Vec<flux_hir::ConstId>, Error> {
        let check_types = !d.mir_typing_staged();
        let prefix = u32::decode(d)?;
        let group_size = chunks::GroupSize::from_header(prefix);
        let (strategy, count) = if group_size.is_some() {
            (PanicStrategy::decode(d)?, d.length()?)
        } else if prefix == u32::MAX {
            let strategy = PanicStrategy::decode(d)?;
            if strategy != PanicStrategy::Unwind {
                return Err(Error::new("noncanonical MIR strategy header"));
            }
            (strategy, d.length()?)
        } else {
            let count = prefix as usize;
            if count > flux_hir::flib::MAX_RECORD_LENGTH || count > d.remaining() {
                return Err(Error::new("metadata allocation limit exceeded"));
            }
            (PanicStrategy::Abort, count)
        };
        if strategy != self.panic_strategy {
            return Err(Error::new("panic strategy mismatch in MIR metadata"));
        }
        // Bodies and inline constants share one immutable signature table.
        let _fields = flux_solve::remember_field_types(sigs);
        let _queries = flux_solve::remember_solver_queries(items, sigs);
        // Local and operand types can repeat across all bodies in this
        // section. Successful type checks only depend on items and sigs.
        let mut validated_types = rustc_hash::FxHashSet::default();
        if let Some(size) = group_size {
            chunks::decode_into(
                self,
                d,
                items,
                sigs,
                count,
                size,
                workers,
                &mut validated_types,
                source.as_ref(),
            )?;
        } else {
            for _ in 0..count {
                let id = decode_map_key::<flux_hir::Function>(d)?;
                if self.bodies.get(id).is_some() {
                    return Err(Error::new("duplicate imported MIR body"));
                }
                let body =
                    decode_function_body(d, items, sigs, id, check_types, &mut validated_types)?;
                self.bodies.insert(id, body);
            }
        }
        self.decode_after_functions(d, items, sigs, workers, source, &mut validated_types)
    }

    /// Reads what [`Self::encode_after_functions`] stored, and returns the
    /// constants for [`Self::validate_values`].
    fn decode_after_functions(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        workers: usize,
        source: Option<DeferredFunctionSource<'_>>,
        validated_types: &mut rustc_hash::FxHashSet<(Ty, u32)>,
    ) -> Result<Vec<flux_hir::ConstId>, Error> {
        let check_types = !d.mir_typing_staged();
        let prefix = u32::decode(d)?;
        if prefix == closures::INDEXED_HEADER {
            closures::decode_indexed(self, d, items, sigs, workers, source.as_ref())?;
        } else if prefix == closures::HEADER {
            closures::decode(self, d, items, sigs, workers)?;
        } else {
            let n = prefix as usize;
            if n > flux_hir::flib::MAX_RECORD_LENGTH || n > d.remaining() {
                return Err(Error::new("metadata allocation limit exceeded"));
            }
            self.decode_serial_closures(d, items, sigs, n, workers, validated_types)?;
        }
        let consts = decode_map::<flux_hir::Const, Body>(d)?;
        for (id, body) in consts.into_entries() {
            if body.constant_owner != Some(id) || body.owner.is_some() {
                return Err(Error::new("MIR constant owner mismatch"));
            }
            if body.param_count != 0 {
                return Err(Error::new("constant MIR has parameters"));
            }
            boundary::body_for_owner(
                &body,
                items,
                sigs,
                flux_ty::ClosureOwner::Const(id),
                check_types,
                validated_types,
            )?;
            if self.consts.get(id).is_some() {
                return Err(Error::new("duplicate imported constant body"));
            }
            self.consts.insert(id, body);
        }
        let prefix = u32::decode(d)?;
        let indexed_values = prefix == values::HEADER;
        let count = if indexed_values {
            d.length()?
        } else {
            let count = prefix as usize;
            if count > flux_hir::flib::MAX_RECORD_LENGTH || count > d.remaining() {
                return Err(Error::new("metadata allocation limit exceeded"));
            }
            count
        };
        let values = decode_map_entries::<flux_hir::Const, Value>(d, count)?;
        let mut pending_values = Vec::new();
        for (id, value) in values.into_entries() {
            if self.const_values.contains_item(id) {
                return Err(Error::new("duplicate imported constant value"));
            }
            self.const_values.items.insert(id, value);
            pending_values.push(id);
        }
        if indexed_values {
            values::decode(&mut self.const_values, d, items, sigs, source)?;
        }
        let discriminants = decode_map::<flux_hir::Struct, Box<[u128]>>(d)?;
        for (id, values) in discriminants.into_entries() {
            let count = items
                .structs
                .get(id)
                .and_then(|s| s.variants.as_ref())
                .ok_or(Error::new("discriminants require an enum"))?
                .len();
            if count != values.len() {
                return Err(Error::new("invalid discriminant count"));
            }
            if self.discriminants.get(id).is_some() {
                return Err(Error::new("duplicate imported discriminants"));
            }
            self.discriminants.insert(id, values);
        }
        self.validate_imported_closures(&d.ids, sigs)?;
        Ok(pending_values)
    }

    /// Checks constant values against their types. An enum of another archive
    /// can decide a layout, so its discriminants must be loaded.
    fn validate_values(
        &self,
        values: &[flux_hir::ConstId],
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
    ) -> Result<(), Error> {
        for &id in values {
            let value = &self.const_values.items[id];
            let ty = *sigs
                .consts
                .get(id)
                .ok_or_else(|| Error::new("missing constant signature"))?;
            boundary::value_for_with_discriminants(value, ty, items, sigs, &self.discriminants, 0)?;
        }
        Ok(())
    }

    /// Adds archives that [`ArchiveTables`] decoded, given in dependency
    /// order, as if each had been decoded into this table.
    pub fn append_archive(
        &mut self,
        archive: DecodedArchive,
        tables: &ArchiveTables<'_>,
    ) -> Result<(), Error> {
        let DecodedArchive { mir, values } = archive;
        let FileMir {
            panic_strategy,
            bodies,
            deferred_functions,
            closures,
            consts,
            const_values,
            discriminants,
            diagnostics: _,
            warnings: _,
            bugs: _,
        } = mir;
        if panic_strategy != self.panic_strategy {
            return Err(Error::new("panic strategy mismatch in MIR metadata"));
        }
        if bodies.iter().any(|(id, _)| self.has_function_body(id))
            || (deferred_functions.functions()).any(|id| self.has_function_body(id))
        {
            return Err(Error::new("duplicate imported MIR body"));
        }
        self.bodies.append(bodies);
        if closures.keys().any(|key| self.has_closure(key))
            || (deferred_functions.closures.keys()).any(|key| self.has_closure(&key))
        {
            return Err(Error::new("duplicate imported closure"));
        }
        self.closures.extend(closures);
        self.deferred_functions.append(deferred_functions);
        for (id, body) in consts.into_entries() {
            if self.consts.insert(id, body).is_some() {
                return Err(Error::new("duplicate imported constant body"));
            }
        }
        let crate::eval::ConstValues {
            items: own,
            instances: _,
            deferred,
        } = const_values;
        if (deferred.keys().chain(own.iter().map(|(id, _)| id)))
            .any(|id| self.const_values.contains_item(id))
        {
            return Err(Error::new("duplicate imported constant value"));
        }
        self.const_values.deferred.extend(&deferred);
        for (id, value) in own.into_entries() {
            self.const_values.items.insert(id, value);
        }
        for (id, values) in discriminants.into_entries() {
            if self.discriminants.insert(id, values).is_some() {
                return Err(Error::new("duplicate imported discriminants"));
            }
        }
        self.validate_values(&values, tables.items, tables.sigs)
    }

    fn decode_serial_closures(
        &mut self,
        d: &mut Decoder<'_>,
        items: &flux_hir::ItemTree,
        sigs: &Signatures,
        n: usize,
        workers: usize,
        validated_types: &mut rustc_hash::FxHashSet<(Ty, u32)>,
    ) -> Result<(), Error> {
        let check_types = !d.mir_typing_staged();
        let workers = workers.min(n / 256);
        if workers > 1 {
            let mut rows = Vec::new();
            let decoded = (|| {
                for _ in 0..n {
                    rows.push((<(ClosureId, ClosureKind)>::decode(d)?, Body::decode(d)?));
                }
                Ok::<_, Error>(())
            })();
            let validate = |row: &ClosureRow, validated_types: &mut _| {
                validate_closure_body(
                    row.0,
                    &row.1,
                    &d.ids,
                    items,
                    sigs,
                    check_types,
                    validated_types,
                )
            };
            let checks = validate_closures_in_parallel(
                &rows,
                workers,
                items,
                sigs,
                validated_types,
                validate,
            );
            // An invalid decoded record at the end of the batch must not
            // hide an earlier validation or duplicate-key error.
            for ((key, body), check) in rows.into_iter().zip(checks) {
                check?;
                if self.closures.insert(key, body).is_some() {
                    return Err(Error::new("duplicate imported closure"));
                }
            }
            decoded?;
        } else {
            for _ in 0..n {
                let key = <(ClosureId, ClosureKind)>::decode(d)?;
                let body = Body::decode(d)?;
                validate_closure_body(
                    key,
                    &body,
                    &d.ids,
                    items,
                    sigs,
                    check_types,
                    validated_types,
                )?;
                if self.closures.insert(key, body).is_some() {
                    return Err(Error::new("duplicate imported closure"));
                }
            }
        }
        Ok(())
    }

    fn validate_imported_closures(
        &self,
        ids: &flux_hir::flib::IdMap,
        sigs: &Signatures,
    ) -> Result<(), Error> {
        let owns = |id: ClosureId| match id.owner {
            flux_ty::ClosureOwner::Function(f) => {
                ids.contains_owned(IdKind::Function, f.into_raw())
            }
            flux_ty::ClosureOwner::Const(c) => ids.contains_owned(IdKind::Const, c.into_raw()),
        };
        let mut pending = Vec::new();
        for (id, body) in self.bodies.iter() {
            if ids.contains_owned(IdKind::Function, id.into_raw()) {
                pending.extend(body.locals.values().map(|l| l.ty));
            }
        }
        for (id, body) in self.consts.iter() {
            if ids.contains_owned(IdKind::Const, id.into_raw()) {
                pending.extend(body.locals.values().map(|l| l.ty));
            }
        }
        for ((id, _), body) in &self.closures {
            if owns(*id) {
                pending.extend(body.locals.values().map(|l| l.ty));
            }
        }
        for (&(function, _), &hidden) in &sigs.hidden {
            if ids.contains_owned(IdKind::Function, function.into_raw()) {
                pending.push(hidden);
            }
        }
        self.validate_imported_closure_types(ids, pending)
    }

    fn validate_imported_closure_types(
        &self,
        ids: &flux_hir::flib::IdMap,
        mut pending: Vec<Ty>,
    ) -> Result<(), Error> {
        let owns = |id: ClosureId| match id.owner {
            flux_ty::ClosureOwner::Function(f) => {
                ids.contains_owned(IdKind::Function, f.into_raw())
            }
            flux_ty::ClosureOwner::Const(c) => ids.contains_owned(IdKind::Const, c.into_raw()),
        };
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(ty) = pending.pop() {
            if !seen.insert(ty) {
                continue;
            }
            if let TyKind::Closure(id, args) = ty.kind()
                && owns(id)
            {
                if args.len() < 3 {
                    return Err(Error::new("invalid imported closure arguments"));
                }
                let kind = flux_ty::ClosureArgs::split(args)
                    .closure_kind()
                    .ok_or_else(|| Error::new("invalid imported closure kind"))?;
                for mode in [ClosureKind::Fn, ClosureKind::FnMut, ClosureKind::FnOnce] {
                    let required = match kind {
                        ClosureKind::Fn => true,
                        ClosureKind::FnMut => mode != ClosureKind::Fn,
                        ClosureKind::FnOnce => mode == ClosureKind::FnOnce,
                    };
                    if required && !self.has_closure(&(id, mode)) {
                        return Err(Error::new("missing imported closure body or shim"));
                    }
                }
            }
            pending.extend(ty.children());
        }
        Ok(())
    }
}

fn validate_closure_body(
    key: (ClosureId, ClosureKind),
    body: &Body,
    ids: &flux_hir::flib::IdMap,
    items: &flux_hir::ItemTree,
    sigs: &Signatures,
    check_types: bool,
    validated_types: &mut rustc_hash::FxHashSet<(Ty, u32)>,
) -> Result<(), Error> {
    let (kind, raw, owner, constant) = match key.0.owner {
        flux_ty::ClosureOwner::Function(f) => (IdKind::Function, f.into_raw(), Some(f), None),
        flux_ty::ClosureOwner::Const(c) => (IdKind::Const, c.into_raw(), None, Some(c)),
    };
    if ids.is_strict() && !ids.contains_owned(kind, raw) {
        return Err(Error::new("closure belongs to another crate"));
    }
    if (body.owner.is_some() && body.owner != owner)
        || (body.constant_owner.is_some() && body.constant_owner != constant)
        || body.param_count != 2
    {
        return Err(Error::new("MIR closure owner mismatch"));
    }
    // Generated Fn-family shims deliberately have no body owner. Their
    // self parameter still records the exact enclosing closure identity.
    let receiver = body
        .locals
        .get(Local::from_raw(1))
        .ok_or_else(|| Error::new("missing closure receiver"))?
        .ty;
    let closure = match (key.1, receiver.kind()) {
        (ClosureKind::Fn, TyKind::Ref(flux_ty::Mutability::Not, ty))
        | (ClosureKind::FnMut, TyKind::Ref(flux_ty::Mutability::Mut, ty)) => ty,
        (ClosureKind::FnOnce, TyKind::Closure(..)) => receiver,
        _ => return Err(Error::new("invalid closure receiver kind")),
    };
    if !matches!(closure.kind(),TyKind::Closure(id,_) if id==key.0) {
        return Err(Error::new("MIR closure receiver identity mismatch"));
    }
    boundary::body_for_owner(body, items, sigs, key.0.owner, check_types, validated_types)?;
    Ok(())
}

type ClosureRow = ((ClosureId, ClosureKind), Body);

fn validate_closures_in_parallel(
    rows: &[ClosureRow],
    workers: usize,
    items: &flux_hir::ItemTree,
    sigs: &Signatures,
    validated_types: &mut rustc_hash::FxHashSet<(Ty, u32)>,
    validate: impl Fn(&ClosureRow, &mut rustc_hash::FxHashSet<(Ty, u32)>) -> Result<(), Error> + Sync,
) -> Vec<Result<(), Error>> {
    // A corruption error can leave fewer decoded rows than the declared count.
    let mut groups = rows.chunks(rows.len().div_ceil(workers).max(1));
    let first = groups.next().unwrap_or_default();
    std::thread::scope(|scope| {
        let validate = &validate;
        let mut helpers = Vec::new();
        for group in groups {
            helpers.push(
                std::thread::Builder::new()
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        let _fields = flux_solve::remember_field_types(sigs);
                        let _queries = flux_solve::remember_solver_queries(items, sigs);
                        let mut types = rustc_hash::FxHashSet::default();
                        group
                            .iter()
                            .map(|row| validate(row, &mut types))
                            .collect::<Vec<_>>()
                    })
                    .map_err(|_| group),
            );
        }
        let mut results: Vec<_> = first
            .iter()
            .map(|row| validate(row, validated_types))
            .collect();
        for helper in helpers {
            match helper {
                Ok(worker) => results.extend(worker.join().expect("closure validator panicked")),
                Err(group) => {
                    results.extend(group.iter().map(|row| validate(row, validated_types)))
                }
            }
        }
        results
    })
}

fn decode_function_body(
    d: &mut Decoder<'_>,
    items: &flux_hir::ItemTree,
    sigs: &Signatures,
    id: flux_hir::FunctionId,
    check_types: bool,
    validated_types: &mut rustc_hash::FxHashSet<(Ty, u32)>,
) -> Result<Body, Error> {
    let body = Body::decode(d)?;
    if body.owner != Some(id) || body.constant_owner.is_some() {
        return Err(Error::new("MIR function owner mismatch"));
    }
    if sigs
        .fns
        .get(id)
        .is_none_or(|sig| sig.params.len() != body.param_count)
    {
        return Err(Error::new("MIR function parameter count mismatch"));
    }
    boundary::body_for_owner(
        &body,
        items,
        sigs,
        flux_ty::ClosureOwner::Function(id),
        check_types,
        validated_types,
    )?;
    Ok(body)
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    #[test]
    fn parallel_closure_validation_keeps_the_first_archive_error() {
        let (_, _, hir) =
            flux_hir::lower_text("closure-import.rs", "fn f(x: u32) -> u32 { (|| x)() }");
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let (&key, body) = mir
            .closures
            .iter()
            .find(|(key, _)| matches!(key.0.owner, flux_ty::ClosureOwner::Function(f) if hir.is_program(f)))
            .unwrap();
        let mut body = body.clone();
        body.param_count = 0;
        let mut encoder = Encoder::new();
        0u32.encode(&mut encoder).unwrap();
        512u32.encode(&mut encoder).unwrap();
        key.encode(&mut encoder).unwrap();
        body.encode(&mut encoder).unwrap();
        encoder.write(&[0xff; 512]);
        let bytes = encoder.into_bytes();

        for workers in [1, 4] {
            assert_eq!(
                FileMir::default().decode_flib_with_workers(
                    &mut Decoder::new(&bytes),
                    &hir.items,
                    &typed.sigs,
                    workers,
                ),
                Err(Error::new("MIR closure owner mismatch"))
            );
        }
    }

    #[test]
    fn mir_section_rejects_invalid_enum_layout_without_bodies() {
        let (_, _, hir) = flux_hir::lower_text("enum-layout.rs", "enum E { Empty, Some(u8) }");
        let mut typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mut mir = crate::build_file(&hir, &typed);
        let id = hir
            .items
            .structs
            .iter()
            .find(|(_, item)| item.name.as_str() == "E")
            .unwrap()
            .0;
        let empty_section = [0; 5 * size_of::<u32>()];
        mir.decode_flib_into(&mut Decoder::new(&empty_section), &hir.items, &typed.sigs)
            .unwrap();
        typed.sigs.variant_starts.insert(id, Box::new([0, 2, 1]));
        assert_eq!(
            mir.decode_flib_into(&mut Decoder::new(&empty_section), &hir.items, &typed.sigs),
            Err(Error::new("invalid imported MIR structure"))
        );
    }

    fn minimal_body() -> Body {
        let mut body = Body::empty(None);
        body.locals.alloc(LocalDecl {
            ty: Ty::UNIT,
            kind: LocalKind::Return,
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: Terminator {
                unwind: crate::UnwindAction::Unreachable,
                kind: TerminatorKind::Return,
                range: TextRange::new(0, 0),
            },
        });
        body
    }

    #[test]
    fn sparse_call_region_index_is_rejected_before_allocation() {
        let body = minimal_body();
        let mut e = Encoder::new();
        body.encode(&mut e).unwrap();
        let bytes = e.into_bytes();
        let mut prefix = Encoder::new();
        encode_arena(&body.locals, &mut prefix).unwrap();
        body.region_annotations.encode(&mut prefix).unwrap();
        body.region_relations.encode(&mut prefix).unwrap();
        let start = prefix.into_bytes().len();
        let mut corrupted = bytes[..start].to_vec();
        let mut row = Encoder::new();
        1u32.encode(&mut row).unwrap();
        u32::MAX.encode(&mut row).unwrap();
        0u32.encode(&mut row).unwrap();
        corrupted.extend_from_slice(&row.into_bytes());
        corrupted.extend_from_slice(&bytes[start + 4..]);
        assert!(Body::decode(&mut Decoder::new(&corrupted)).is_err());
    }

    #[test]
    fn sparse_reification_index_is_rejected_before_allocation() {
        let body = minimal_body();
        let mut e = Encoder::new();
        body.encode(&mut e).unwrap();
        let bytes = e.into_bytes();
        let mut prefix = Encoder::new();
        encode_arena(&body.locals, &mut prefix).unwrap();
        body.region_annotations.encode(&mut prefix).unwrap();
        body.region_relations.encode(&mut prefix).unwrap();
        encode_map(&body.call_regions, &mut prefix).unwrap();
        let start = prefix.into_bytes().len();
        let mut corrupted = bytes[..start].to_vec();
        let mut row = Encoder::new();
        1u32.encode(&mut row).unwrap();
        u32::MAX.encode(&mut row).unwrap();
        0u32.encode(&mut row).unwrap();
        corrupted.extend_from_slice(&row.into_bytes());
        corrupted.extend_from_slice(&bytes[start + 4..]);
        assert!(Body::decode(&mut Decoder::new(&corrupted)).is_err());
    }

    #[test]
    fn reification_rows_round_trip_and_reject_unrelated_assignments() {
        let (_, _, hir) = flux_hir::lower_text(
            "reification.rs",
            "fn require<T:'static>(){} fn probe(){let p:fn()=require::<&'static u32>;p();}",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let id = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap()
            .0;
        let body = &mir.bodies[id];
        let (local, rows) = body.operand_type_args.iter().next().unwrap();
        assert_eq!(rows[0].1.as_ref(), &[flux_ty::regions::Region::Static]);
        let mut e = Encoder::new();
        body.encode(&mut e).unwrap();
        let bytes = e.into_bytes();
        let mut d = Decoder::new(&bytes);
        let decoded = Body::decode(&mut d).unwrap();
        d.finish().unwrap();
        boundary::body(&decoded, &hir.items, &typed.sigs, true).unwrap();
        assert_eq!(decoded.operand_type_args.get(local), Some(rows));
        for row in [
            vec![(u32::MAX, rows[0].1.clone())],
            vec![(0, Box::new([]))],
            vec![(0, Box::new([flux_ty::regions::Region::Param(u32::MAX)]))],
            vec![(0, Box::new([flux_ty::regions::Region::Late(0)]))],
            vec![rows[0].clone(), rows[0].clone()],
        ] {
            let mut bad = decoded.clone();
            bad.operand_type_args.insert(local, row);
            assert!(boundary::body(&bad, &hir.items, &typed.sigs, true).is_err());
        }
        let mut bad = decoded.clone();
        bad.locals[local].kind = LocalKind::Param;
        assert!(boundary::body(&bad, &hir.items, &typed.sigs, true).is_err());
        let (block, statement) = decoded
            .blocks
            .iter()
            .find_map(|(block, data)| {
                data.statements
                    .iter()
                    .position(|s| {
                        matches!(&s.kind,
                StatementKind::Assign(dest, _) if dest.local == local)
                    })
                    .map(|s| (block, s))
            })
            .unwrap();
        let mut bad = decoded.clone();
        let duplicate = bad.blocks[block].statements[statement].clone();
        bad.blocks[block].statements.push(duplicate);
        assert!(boundary::body(&bad, &hir.items, &typed.sigs, true).is_err());
        let mut bad = decoded;
        bad.blocks[block].statements.remove(statement);
        assert!(boundary::body(&bad, &hir.items, &typed.sigs, true).is_err());
    }

    #[test]
    fn reification_owner_rows_survive_metadata_validation() {
        use flux_ty::regions::{IMPL_SELF_ARG, Region, TRAIT_LIFETIMES_ARG};

        let (_, _, hir) = flux_hir::lower_text(
            "owner-reification.rs",
            "struct S; trait Tr<'a> {fn get();} impl Tr<'static> for S {fn get(){}}
             struct Inherent<'a>(&'a u32); impl<'a> Inherent<'a> {fn get(){}}
             fn probe(){let _:fn()=<S as Tr<'static>>::get; let _:fn()=Inherent::<'static>::get;}",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let (id, _) = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap();
        let mut encoder = Encoder::new();
        mir.bodies[id].encode(&mut encoder).unwrap();
        let bytes = encoder.into_bytes();
        let mut decoder = Decoder::new(&bytes);
        let body = Body::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        boundary::body(&body, &hir.items, &typed.sigs, true).unwrap();
        for index in [TRAIT_LIFETIMES_ARG, IMPL_SELF_ARG] {
            let (local, _) = body
                .operand_type_args
                .iter()
                .find(|(_, rows)| rows.as_slice() == [(index, [Region::Static].into())])
                .unwrap();
            let mut bad = body.clone();
            bad.operand_type_args
                .insert(local, vec![(index, Box::new([]))]);
            assert!(boundary::body(&bad, &hir.items, &typed.sigs, true).is_err());
        }
    }

    #[test]
    fn duplicate_span_records_are_rejected() {
        let mut body = minimal_body();
        body.fn_spans.insert(BasicBlock::from_raw(0), 2);
        let mut e = Encoder::new();
        body.encode(&mut e).unwrap();
        let mut bytes = e.into_bytes();
        let mut without_spans = body.clone();
        without_spans.fn_spans.clear();
        let mut prefix = Encoder::new();
        without_spans.encode(&mut prefix).unwrap();
        let start = prefix.into_bytes().len() - 4;
        bytes[start..start + 4].copy_from_slice(&2u32.to_le_bytes());
        let duplicate = bytes[start + 4..].to_vec();
        bytes.extend_from_slice(&duplicate);
        assert!(Body::decode(&mut Decoder::new(&bytes)).is_err());
    }

    fn checked_context() -> (Body, flux_hir::ItemTree, Signatures) {
        let (_, _, hir) = flux_hir::lower_text(
            "bounds.rs",
            "fn probe() {}
",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mir = crate::build_file(&hir, &typed);
        let id = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap()
            .0;
        let body = mir.bodies[id].clone();
        boundary::body(&body, &hir.items, &typed.sigs, true).unwrap();
        (body, hir.items, typed.sigs)
    }

    #[test]
    fn address_mapping_round_trips_and_rejects_invalid_operand_shapes() {
        let (_, _, hir) = flux_hir::lower_text(
            "mapping.rs",
            "fn probe(pointer:*const [u8],address:usize)->*const [u8]{pointer.with_addr(address)}",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let owner = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap()
            .0;
        let (items, sigs) = (hir.items, typed.sigs);
        let mut body = minimal_body();
        body.owner = Some(owner);
        let pointer_ty = Ty::raw_ptr(
            flux_ty::Mutability::Not,
            Ty::slice(Ty::int(flux_ty::IntTy::U8)),
        );
        body.locals[Body::RETURN].ty = pointer_ty;
        let pointer = body.locals.alloc(LocalDecl {
            ty: pointer_ty,
            kind: LocalKind::Param,
        });
        let address = body.locals.alloc(LocalDecl {
            ty: Ty::int(flux_ty::IntTy::Usize),
            kind: LocalKind::Param,
        });
        body.param_count = 2;
        body.blocks[Body::entry()].statements.push(Statement {
            kind: StatementKind::Assign(
                Body::RETURN.into(),
                Rvalue::WithAddr(Operand::Copy(pointer.into()), Operand::Copy(address.into())),
            ),
            range: TextRange::default(),
        });
        boundary::body(&body, &items, &sigs, true).unwrap();
        assert!(crate::validate::validate(&items, &sigs, &[], &body).is_empty());
        let mut encoded = Encoder::new();
        body.encode(&mut encoded).unwrap();
        let bytes = encoded.into_bytes();
        let mut decoder = Decoder::new(&bytes);
        let decoded = Body::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        boundary::body(&decoded, &items, &sigs, true).unwrap();
        assert_eq!(body.blocks[Body::entry()], decoded.blocks[Body::entry()]);
        let mut bad = decoded.clone();
        bad.locals[address].ty = Ty::BOOL;
        assert!(boundary::body(&bad, &items, &sigs, true).is_err());
        let mut bad = decoded.clone();
        bad.locals[pointer].ty = Ty::int(flux_ty::IntTy::Usize);
        assert!(boundary::body(&bad, &items, &sigs, true).is_err());
        let mut bad = decoded;
        bad.locals[Body::RETURN].ty = Ty::raw_ptr(
            flux_ty::Mutability::Mut,
            Ty::slice(Ty::int(flux_ty::IntTy::U8)),
        );
        assert!(boundary::body(&bad, &items, &sigs, true).is_err());
    }

    #[test]
    fn out_of_range_place_fields_fail_before_type_validator() {
        let (mut body, items, sigs) = checked_context();
        body.blocks[BasicBlock::from_raw(0)]
            .statements
            .push(Statement {
                kind: StatementKind::Assign(
                    Place::from(Body::RETURN).field(u32::MAX),
                    Rvalue::Use(Operand::Const(Constant::Unit)),
                ),
                range: TextRange::new(0, 0),
            });
        assert!(boundary::body(&body, &items, &sigs, true).is_err());
    }

    #[test]
    fn staged_suites_skip_only_type_checks() {
        let (mut body, items, sigs) = checked_context();
        let mut assign = |value| {
            body.blocks[BasicBlock::from_raw(0)]
                .statements
                .push(Statement {
                    kind: StatementKind::Assign(
                        Place::from(Body::RETURN),
                        Rvalue::Use(Operand::Const(value)),
                    ),
                    range: TextRange::new(0, 0),
                });
        };
        // A `bool` stored into a `()` return place is well formed but ill-typed.
        assign(Constant::Bool(true));
        assert!(boundary::body(&body, &items, &sigs, true).is_err());
        boundary::body(&body, &items, &sigs, false).unwrap();
        body.in_core = true;
        assert!(boundary::body(&body, &items, &sigs, false).is_err());
    }

    #[test]
    fn imported_privileges_and_inconsistent_capture_rows_fail() {
        let (mut body, items, sigs) = checked_context();
        body.in_core = true;
        assert!(boundary::body(&body, &items, &sigs, true).is_err());
        body.in_core = false;
        body.upvars = Some(Upvars {
            kind: ClosureKind::Fn,
            names: vec!["captured".into()],
            by_ref: vec![],
            mutable: vec![],
            annotated_refs: false,
            fixed_args: vec![],
        });
        assert!(boundary::body(&body, &items, &sigs, true).is_err());
    }
}

#[cfg(test)]
mod closure_presence_tests {
    use super::*;

    #[test]
    fn imported_closure_types_require_every_callable_shim() {
        let (_, _, hir) = flux_hir::lower_text(
            "closure-presence.rs",
            "fn main() { let plus = |x: u32| x + 1; let _ = plus(1); }",
        );
        let typed = crate::check_file(&hir);
        assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
        let mut mir = crate::build_file(&hir, &typed);
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let own = hir.items.main_crate();
        let mut ids = flux_hir::flib::IdMap::default();
        for (id, f) in hir.items.functions.iter() {
            if hir.items.modules[f.loc.module].krate == own {
                ids.mark_owned(IdKind::Function, id.into_raw());
            }
        }
        mir.validate_imported_closures(&ids, &typed.sigs).unwrap();
        let key = mir
            .closures
            .keys()
            .find(|(id, kind)| {
                *kind == ClosureKind::FnOnce
                    && match id.owner {
                        flux_ty::ClosureOwner::Function(f) => {
                            ids.contains_owned(IdKind::Function, f.into_raw())
                        }
                        _ => false,
                    }
            })
            .copied()
            .expect("source closure has an FnOnce shim");
        mir.closures.remove(&key);
        assert_eq!(
            mir.validate_imported_closures(&ids, &typed.sigs),
            Err(Error::new("missing imported closure body or shim"))
        );
    }
}
