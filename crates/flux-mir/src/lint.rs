//! rustc's deny-by-default lints for overflows and panics known at
//! compile time: `let x: u8 = 255; x + 1` is "this arithmetic operation
//! will overflow" (`arithmetic_overflow`), and `1 / 0` "this operation
//! will panic at runtime" (`unconditional_panic`). They apply even with
//! overflow checks off, so a program with them does not compile.
//!
//! As rustc's `KnownPanicsLint` does, this propagates known values
//! through the body's blocks in reverse postorder, once: a local assigned
//! once keeps its value everywhere, one assigned more often only within
//! the block that assigned it, and one that is borrowed never has a
//! known value.

use rustc_hash::FxHashMap;

use crate::eval::{Value, binary, sign_extend, truncate};
use crate::{
    AssertMessage, BasicBlock, BinOp, Body, Constant, Local, Operand, Rvalue, StatementKind,
    TerminatorKind, UnOp,
};
use flux_hir::Diagnostic;

const ARITHMETIC_OVERFLOW: &str = "arithmetic_overflow";
const UNCONDITIONAL_PANIC: &str = "unconditional_panic";
pub(crate) const NAMES: &[&str] = &[ARITHMETIC_OVERFLOW, UNCONDITIONAL_PANIC];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Assigned once: its value holds wherever it is used.
    Everywhere,
    /// Assigned more than once: its value holds in the block that
    /// assigned it.
    InBlock,
    Never,
}

/// Emit each lint violation before applying its source scope's lint level.
pub(crate) fn check(
    body: &Body,
    sigs: &flux_ty::Signatures,
    consts: &crate::eval::ConstValues,
    mut emit: impl FnMut(&'static str, Diagnostic),
) {
    if body.in_core {
        return;
    }
    let modes = modes(body);
    let mut known: FxHashMap<Local, Value> = FxHashMap::default();
    // Blocks a known condition rules out are not checked, as in rustc:
    // `if false { 255u8 + 1 }` compiles.
    let mut reachable = vec![false; body.blocks.len()];
    reachable[0] = true;
    for block in reverse_postorder(body) {
        if !reachable[block.index()] {
            continue;
        }
        let data = &body.blocks[block];
        let mut assigned_here = Vec::new();
        for statement in &data.statements {
            let StatementKind::Assign(dest, rvalue) = &statement.kind else {
                continue;
            };
            let value = evaluate(body, sigs, rvalue, &known, consts, || {
                emit(
                    ARITHMETIC_OVERFLOW,
                    Diagnostic::new(statement.range, "this arithmetic operation will overflow"),
                );
            });
            if !dest.projection.is_empty() {
                continue;
            }
            match (value, modes[dest.local.index()]) {
                (Some(value), Mode::Everywhere | Mode::InBlock) => {
                    known.insert(dest.local, value);
                    assigned_here.push(dest.local);
                }
                _ => {
                    known.remove(&dest.local);
                }
            }
        }
        let taken = match &data.terminator.kind {
            // Which variant's discriminant a value is needs the values
            // of all; the operand is never known anyway.
            TerminatorKind::SwitchInt {
                variants: Some(_), ..
            } => None,
            TerminatorKind::SwitchInt {
                discr,
                targets,
                otherwise,
                variants: None,
            } => match operand(discr, &known, consts) {
                Some(Value::Int { bits, .. }) => Some(
                    targets
                        .iter()
                        .find(|&&(v, _)| v == bits)
                        .map_or(*otherwise, |&(_, t)| t),
                ),
                Some(Value::Bool(b)) => Some(
                    targets
                        .iter()
                        .find(|&&(v, _)| v == u128::from(b))
                        .map_or(*otherwise, |&(_, t)| t),
                ),
                _ => None,
            },
            _ => None,
        };
        match taken {
            Some(target) => reachable[target.index()] = true,
            None => {
                for successor in data.terminator.successors() {
                    reachable[successor.index()] = true;
                }
            }
        }
        match &data.terminator.kind {
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                ..
            } => {
                if let Some(Value::Bool(value)) = operand(cond, &known, consts)
                    && value != *expected
                {
                    let name = match msg {
                        AssertMessage::DivisionOverflow(..)
                        | AssertMessage::RemainderOverflow(..) => ARITHMETIC_OVERFLOW,
                        _ => UNCONDITIONAL_PANIC,
                    };
                    emit(
                        name,
                        Diagnostic::new(
                            data.terminator.range,
                            "this operation will panic at runtime",
                        ),
                    );
                }
            }
            TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
                known.remove(&dest.local);
            }
            _ => {}
        }
        for local in assigned_here {
            if modes[local.index()] == Mode::InBlock {
                known.remove(&local);
            }
        }
    }
}

/// How far each local's known value may be propagated.
fn modes(body: &Body) -> Vec<Mode> {
    let mut assignments = vec![0u32; body.locals.len()];
    // Parameters are assigned on entry, as in rustc's KnownPanicsLint.
    for count in assignments.iter_mut().skip(1).take(body.param_count) {
        *count = 1;
    }
    let mut modes = vec![Mode::Everywhere; body.locals.len()];
    for data in body.blocks.values() {
        for statement in &data.statements {
            if let StatementKind::Assign(dest, rvalue) = &statement.kind {
                assignments[dest.local.index()] += 1;
                if !dest.projection.is_empty() {
                    modes[dest.local.index()] = Mode::Never;
                }
                if let Rvalue::Ref { place, .. } = rvalue
                    && !place.has_deref()
                {
                    modes[place.local.index()] = Mode::Never;
                }
            }
        }
        if let TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } =
            &data.terminator.kind
        {
            assignments[dest.local.index()] += 1;
        }
    }
    for (mode, &count) in modes.iter_mut().zip(&assignments) {
        if *mode == Mode::Everywhere && count > 1 {
            *mode = Mode::InBlock;
        }
    }
    modes
}

pub(crate) fn reverse_postorder(body: &Body) -> Vec<BasicBlock> {
    let entry = Body::entry();
    let mut visited = vec![false; body.blocks.len()];
    let mut order = Vec::new();
    let mut stack = vec![(entry, body.blocks[entry].terminator.successors())];
    visited[entry.index()] = true;
    while let Some((block, successors)) = stack.last_mut() {
        if let Some(next) = successors.next() {
            if !std::mem::replace(&mut visited[next.index()], true) {
                stack.push((next, body.blocks[next].terminator.successors()));
            }
        } else {
            order.push(*block);
            stack.pop();
        }
    }
    order.reverse();
    order
}

fn operand(
    op: &Operand,
    known: &FxHashMap<Local, Value>,
    consts: &crate::eval::ConstValues,
) -> Option<Value> {
    match op {
        Operand::Copy(place) | Operand::Move(place) if place.projection.is_empty() => {
            known.get(&place.local).cloned()
        }
        Operand::Copy(_) | Operand::Move(_) => None,
        Operand::Const(Constant::Float { bits, ty }) => Some(Value::Float {
            bits: *bits,
            ty: *ty,
        }),
        Operand::Const(Constant::Int { bits, ty }) => Some(Value::Int {
            bits: *bits,
            ty: *ty,
        }),
        Operand::Const(Constant::Bool(b)) => Some(Value::Bool(*b)),
        Operand::Const(Constant::Char(c)) => Some(Value::Int {
            bits: u128::from(*c),
            ty: flux_ty::IntTy::U32,
        }),
        Operand::Const(Constant::Item { id, args, .. }) => match consts.get(*id, args)? {
            value @ (Value::Int { .. } | Value::Float { .. } | Value::Bool(_)) => {
                Some(value.clone())
            }
            Value::Uninit(_)
            | Value::ByteFill { .. }
            | Value::Function(_)
            | Value::DynPointer { .. }
            | Value::Aggregate(_)
            | Value::Variant { .. }
            | Value::Union { .. }
            | Value::UnionBytes(_)
            | Value::Static(_)
            | Value::StaticPart { .. }
            | Value::Ref(_)
            | Value::InteriorRef(_)
            | Value::PointerOffset { .. }
            | Value::PointerView { .. }
            | Value::FramePointer { .. }
            | Value::LocalRef { .. }
            | Value::RawAddr(_) => None,
        },
        Operand::Const(
            Constant::Unit
            | Constant::Inline { .. }
            | Constant::TyConst { .. }
            | Constant::FnItem(_)
            | Constant::CStr(_)
            | Constant::Static { .. }
            | Constant::ItemRef { .. }
            | Constant::Fn { .. }
            | Constant::Promoted { .. },
        ) => None,
    }
}

/// The value of `rvalue`, if known, reporting an operation known to
/// overflow.
fn evaluate(
    body: &Body,
    sigs: &flux_ty::Signatures,
    rvalue: &Rvalue,
    known: &FxHashMap<Local, Value>,
    consts: &crate::eval::ConstValues,
    mut overflow: impl FnMut(),
) -> Option<Value> {
    match rvalue {
        Rvalue::Use(op) => operand(op, known, consts),
        Rvalue::BinaryOp(op @ (BinOp::Shl | BinOp::Shr), l, r) => {
            // A known shift amount is enough to know it overflows.
            let amount = operand(r, known, consts)?;
            let width = body.operand_ty(l, sigs).as_int()?.bits();
            if let Value::Int { bits, ty } = amount
                && (sign_extend(bits, ty) < 0 || sign_extend(bits, ty) >= i128::from(width))
            {
                overflow();
                return None;
            }
            binary(*op, &operand(l, known, consts)?, &amount).ok()
        }
        Rvalue::BinaryOp(op, l, r) => {
            let (l, r) = (operand(l, known, consts)?, operand(r, known, consts)?);
            match binary(*op, &l, &r) {
                Ok(value) => Some(value),
                // Division is checked by an assertion before it.
                Err(_) if matches!(op, BinOp::Div | BinOp::Rem) => None,
                Err(_) => {
                    overflow();
                    None
                }
            }
        }
        Rvalue::UnaryOp(op, value) => match (op, operand(value, known, consts)?) {
            (UnOp::Not, Value::Bool(b)) => Some(Value::Bool(!b)),
            (UnOp::Not, Value::Int { bits, ty }) => Some(Value::Int {
                bits: truncate(!bits, ty),
                ty,
            }),
            (UnOp::Neg, Value::Int { bits, ty }) => {
                if ty.is_signed() && bits == 1u128 << (ty.bits() - 1) {
                    overflow();
                    return None;
                }
                Some(Value::Int {
                    bits: truncate(bits.wrapping_neg(), ty),
                    ty,
                })
            }
            _ => None,
        },
        Rvalue::Cast(op, to) => {
            let value = operand(op, known, consts)?;
            if let Some(result) = crate::eval::float_cast(&value, *to) {
                return Some(result);
            }
            let bits = match value {
                Value::Float { .. } => return None,
                Value::Int { bits, ty } => sign_extend(bits, ty) as u128,
                Value::Bool(b) => u128::from(b),
                Value::Uninit(_)
                | Value::ByteFill { .. }
                | Value::Function(_)
                | Value::DynPointer { .. }
                | Value::Aggregate(_)
                | Value::Variant { .. }
                | Value::Union { .. }
                | Value::UnionBytes(_)
                | Value::Static(_)
                | Value::StaticPart { .. }
                | Value::Ref(_)
                | Value::InteriorRef(_)
                | Value::PointerOffset { .. }
                | Value::PointerView { .. }
                | Value::FramePointer { .. }
                | Value::LocalRef { .. }
                | Value::RawAddr(_) => {
                    return None;
                }
            };
            let to = to.scalar_int()?;
            Some(Value::Int {
                bits: truncate(bits, to),
                ty: to,
            })
        }
        Rvalue::WithAddr(..)
        | Rvalue::OffsetOf(..)
        | Rvalue::InlineAsm { .. }
        | Rvalue::Aggregate(..)
        | Rvalue::Ref { .. }
        | Rvalue::Discriminant(_)
        | Rvalue::DiscriminantForDrop(_)
        | Rvalue::Len { .. }
        | Rvalue::Repeat(..)
        | Rvalue::Unsize(..)
        | Rvalue::Subslice { .. } => None,
    }
}
