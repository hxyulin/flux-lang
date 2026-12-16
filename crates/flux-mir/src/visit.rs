//! Visits the places and operands of a body, so that passes over MIR state
//! only what they change.

use crate::{
    AssertMessage, BasicBlock, BasicBlockData, Local, Operand, Place, Projection, ProjectionElem,
    Rvalue, Statement, StatementKind, Terminator, TerminatorKind, UnwindAction,
};

/// What an instruction does with a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// Copies or moves the value out, or reads its length or variant.
    Read,
    /// Assigns the place.
    Write,
    /// Takes its address.
    Borrow,
    /// Drops the value in it.
    Drop,
    /// Names it without a run-time effect.
    Mention,
}

/// Calls `visit` with each place `operand` reads.
fn operand_place(operand: &mut Operand, visit: &mut impl FnMut(&mut Place, Use)) {
    if let Operand::Copy(place) | Operand::Move(place) = operand {
        visit(place, Use::Read);
    }
}

impl Rvalue {
    /// The operands it reads, as [`Rvalue::operands`] gives them.
    pub(crate) fn operands_mut(&mut self) -> impl Iterator<Item = &mut Operand> {
        let (fixed, rest): ([Option<&mut Operand>; 3], &mut [Operand]) = match self {
            Self::Use(op)
            | Self::UnaryOp(_, op)
            | Self::Cast(op, _)
            | Self::Repeat(op, _)
            | Self::Unsize(op, _) => ([Some(op), None, None], &mut []),
            Self::WithAddr(l, r) | Self::BinaryOp(_, l, r) => ([Some(l), Some(r), None], &mut []),
            Self::Subslice { slice, start, end } => {
                ([Some(slice), Some(start), Some(end)], &mut [])
            }
            Self::Aggregate(_, ops) | Self::InlineAsm { inputs: ops, .. } => {
                ([None, None, None], ops)
            }
            Self::OffsetOf(..)
            | Self::Ref { .. }
            | Self::Discriminant(_)
            | Self::DiscriminantForDrop(_)
            | Self::Len { .. } => ([None, None, None], &mut []),
        };
        fixed.into_iter().flatten().chain(rest)
    }
}

/// The operands of `message`, which only constant evaluation reads.
fn message_operands(message: &mut AssertMessage) -> impl Iterator<Item = &mut Operand> {
    let (first, second) = match message {
        AssertMessage::DivisionByZero(a) | AssertMessage::RemainderByZero(a) => (a, None),
        AssertMessage::DivisionOverflow(a, b)
        | AssertMessage::RemainderOverflow(a, b)
        | AssertMessage::BoundsCheck { len: a, index: b } => (a, Some(b)),
    };
    std::iter::once(first).chain(second)
}

impl TerminatorKind {
    /// The operands it reads, then those its assertion message repeats.
    pub(crate) fn operands_mut(&mut self) -> impl Iterator<Item = &mut Operand> {
        let (first, rest, message): (
            Option<&mut Operand>,
            &mut [Operand],
            Option<&mut AssertMessage>,
        ) = match self {
            Self::SwitchInt { discr, .. } => (Some(discr), &mut [], None),
            Self::Call { args, .. } => (None, args, None),
            Self::CallIndirect { callee, args, .. } => (Some(callee), args, None),
            Self::Assert { cond, msg, .. } => (Some(cond), &mut [], Some(msg)),
            Self::Goto(_)
            | Self::Drop { .. }
            | Self::Return
            | Self::UnwindResume
            | Self::UnwindTerminate
            | Self::Unreachable => (None, &mut [], None),
        };
        first
            .into_iter()
            .chain(rest)
            .chain(message.into_iter().flat_map(message_operands))
    }
}

/// Calls `visit` with each place in `statement`.
pub(crate) fn statement_places(statement: &mut Statement, visit: &mut impl FnMut(&mut Place, Use)) {
    match &mut statement.kind {
        StatementKind::Assign(dest, rvalue) => {
            match rvalue {
                Rvalue::Ref { place, .. } => visit(place, Use::Borrow),
                Rvalue::Discriminant(place)
                | Rvalue::DiscriminantForDrop(place)
                | Rvalue::Len { place, .. } => visit(place, Use::Read),
                _ => {}
            }
            for operand in rvalue.operands_mut() {
                operand_place(operand, visit);
            }
            visit(dest, Use::Write);
        }
        StatementKind::PlaceMention(place) => visit(place, Use::Mention),
        StatementKind::StorageDead(_) => {}
    }
}

/// Calls `visit` with each place in `terminator`.
pub(crate) fn terminator_places(
    terminator: &mut Terminator,
    visit: &mut impl FnMut(&mut Place, Use),
) {
    for operand in terminator.kind.operands_mut() {
        operand_place(operand, visit);
    }
    match &mut terminator.kind {
        TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
            visit(dest, Use::Write);
        }
        TerminatorKind::Drop { place, .. } => visit(place, Use::Drop),
        _ => {}
    }
}

/// Renames the local `place` starts at and those that index it.
fn rename_place(place: &mut Place, rename: &impl Fn(Local) -> Local) {
    place.local = rename(place.local);
    if place.index_locals().any(|local| rename(local) != local) {
        place.projection =
            Projection::from_exact_iter(place.projection.iter().map(|&elem| match elem {
                ProjectionElem::Index(local) => ProjectionElem::Index(rename(local)),
                elem => elem,
            }));
    }
}

/// Renames every local in `block`.
pub(crate) fn rename_locals(block: &mut BasicBlockData, rename: &impl Fn(Local) -> Local) {
    let visit = &mut |place: &mut Place, _| rename_place(place, rename);
    for statement in &mut block.statements {
        if let StatementKind::StorageDead(local) = &mut statement.kind {
            *local = rename(*local);
        }
        statement_places(statement, visit);
    }
    terminator_places(&mut block.terminator, visit);
}

/// Renames every block `terminator` continues at.
pub(crate) fn rename_targets(
    terminator: &mut Terminator,
    rename: &impl Fn(BasicBlock) -> BasicBlock,
) {
    match &mut terminator.kind {
        TerminatorKind::Goto(target)
        | TerminatorKind::Drop { target, .. }
        | TerminatorKind::Assert { target, .. } => *target = rename(*target),
        TerminatorKind::Call { target, .. } | TerminatorKind::CallIndirect { target, .. } => {
            if let Some(target) = target {
                *target = rename(*target);
            }
        }
        TerminatorKind::SwitchInt {
            targets, otherwise, ..
        } => {
            for (_, target) in targets {
                *target = rename(*target);
            }
            *otherwise = rename(*otherwise);
        }
        TerminatorKind::Return
        | TerminatorKind::UnwindResume
        | TerminatorKind::UnwindTerminate
        | TerminatorKind::Unreachable => {}
    }
    if let UnwindAction::Cleanup(target) = &mut terminator.unwind {
        *target = rename(*target);
    }
}
