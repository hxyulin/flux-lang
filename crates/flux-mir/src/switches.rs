//! Joins the discriminant tests of a `match` into one switch.
//!
//! Each arm tests its own pattern, so the arms of a `match` on an enum read
//! its discriminant one after another, and finding the last arm's variant
//! takes as many branches as there are arms.

use crate::{
    BasicBlock, Body, LocalKind, Operand, Place, Rvalue, StatementKind, TerminatorKind,
    UnwindAction,
};

/// The fewest tests worth a switch of their own.
const MIN_TESTS: usize = 4;

/// A block that ends by testing the variant of `place`.
struct Test {
    place: Place,
    /// The block does nothing else, so a jump to it may skip it.
    only: bool,
}

/// The test at the end of `block`. The local that holds its discriminant is
/// verified to be single-use and unborrowed before `only` allows skipping it.
fn test(body: &Body, block: BasicBlock, borrowed: &[bool], reads: &[u32]) -> Option<Test> {
    let data = &body.blocks[block];
    let TerminatorKind::SwitchInt {
        discr: Operand::Copy(tag) | Operand::Move(tag),
        variants: Some(_),
        ..
    } = &data.terminator.kind
    else {
        return None;
    };
    let [before @ .., last] = data.statements.as_slice() else {
        return None;
    };
    match &last.kind {
        StatementKind::Assign(dest, Rvalue::Discriminant(place)) if dest == tag => Some(Test {
            place: place.clone(),
            only: before.is_empty()
                && tag.projection.is_empty()
                && !borrowed[tag.local.index()]
                && reads[tag.local.index()] == 1,
        }),
        _ => None,
    }
}

/// The variants known at the start of each block: those its one way in
/// tested, whose places nothing has changed since.
type Known = Vec<(Place, u128)>;

pub(crate) fn join(body: &mut Body) {
    let borrowed = borrowed_locals(body);
    let reads = local_reads(body);
    let tests: Vec<Option<Test>> = (0..body.blocks.len())
        .map(|i| test(body, BasicBlock::from_raw(i as u32), &borrowed, &reads))
        .collect();
    if tests.iter().flatten().filter(|test| test.only).count() < MIN_TESTS {
        return;
    }
    let mut preds = vec![0u32; body.blocks.len()];
    preds[Body::entry().index()] = 1;
    for data in body.blocks.values() {
        for successor in data.terminator.successors() {
            preds[successor.index()] += 1;
        }
    }
    let mut visited = vec![false; body.blocks.len()];
    let mut joined = vec![false; body.blocks.len()];
    let mut pending: Vec<(BasicBlock, Known)> = vec![(Body::entry(), Vec::new())];
    while let Some((block, mut known)) = pending.pop() {
        if std::mem::replace(&mut visited[block.index()], true) {
            continue;
        }
        if preds[block.index()] != 1 {
            known.clear();
        }
        let data = &body.blocks[block];
        for statement in &data.statements {
            let StatementKind::Assign(dest, value) = &statement.kind else {
                continue;
            };
            // A local without borrows is not part of any other place.
            if dest.projection.is_empty()
                && !borrowed[dest.local.index()]
                && !matches!(value, Rvalue::InlineAsm { .. })
            {
                known.retain(|(place, _)| {
                    place.local != dest.local && place.index_locals().all(|l| l != dest.local)
                });
            } else {
                known.clear();
            }
        }
        if !matches!(
            data.terminator.kind,
            TerminatorKind::Goto(_) | TerminatorKind::SwitchInt { .. }
        ) {
            known.clear();
        }
        let own = tests[block.index()].as_ref().map(|test| &test.place);
        // Where a jump to `to` gets, past the tests with known results.
        let past = |body: &Body, known: &Known, value: Option<u128>, mut to: BasicBlock| {
            // Tests of a loop without other code lead back to the first.
            for _ in 0..tests.len() {
                let Some(test) = tests[to.index()].as_ref().filter(|test| test.only) else {
                    break;
                };
                let value = value
                    .filter(|_| own == Some(&test.place))
                    .or_else(|| Some(known.iter().find(|(place, _)| *place == test.place)?.1));
                let Some(value) = value else { break };
                to = target(&body.blocks[to].terminator.kind, value);
            }
            to
        };
        let mut kind = data.terminator.kind.clone();
        match &mut kind {
            TerminatorKind::Goto(to) => *to = past(body, &known, None, *to),
            TerminatorKind::SwitchInt {
                targets, otherwise, ..
            } => {
                for (value, to) in targets.iter_mut() {
                    *to = past(body, &known, Some(*value), *to);
                }
                *otherwise = past(body, &known, None, *otherwise);
                // A test another switch took in stays as it is: each way
                // into the middle of a `match` would copy the rest of it.
                while !joined[block.index()]
                    && let Some(next) = tests[otherwise.index()].as_ref()
                    && next.only
                    && own == Some(&next.place)
                    && !std::mem::replace(&mut joined[otherwise.index()], true)
                {
                    let TerminatorKind::SwitchInt {
                        targets: more,
                        otherwise: rest,
                        ..
                    } = &body.blocks[*otherwise].terminator.kind
                    else {
                        unreachable!("tests are switches")
                    };
                    for &(value, to) in more {
                        if targets.iter().all(|&(v, _)| v != value) {
                            targets.push((value, past(body, &known, Some(value), to)));
                        }
                    }
                    *otherwise = past(body, &known, None, *rest);
                }
            }
            _ => {}
        }
        for successor in kind.successors() {
            preds[successor.index()] += 1;
        }
        let old = std::mem::replace(&mut body.blocks[block].terminator.kind, kind);
        let mut left: Vec<BasicBlock> = old.successors().collect();
        while let Some(block) = left.pop() {
            preds[block.index()] -= 1;
            if preds[block.index()] == 0 {
                left.extend(body.blocks[block].terminator.successors());
            }
        }
        // The first arm is next: its tests may be the only other way to the
        // second's.
        let terminator = &body.blocks[block].terminator;
        pending.extend(terminator.successors().map(|block| (block, known.clone())));
        if let (Some(place), TerminatorKind::SwitchInt { targets, .. }) = (own, &terminator.kind) {
            for &(value, to) in targets.iter().rev() {
                let mut known = known.clone();
                known.push((place.clone(), value));
                pending.push((to, known));
            }
        }
    }
    body.discard_unreachable();
}

/// Where a switch goes for `value`.
fn target(kind: &TerminatorKind, value: u128) -> BasicBlock {
    let TerminatorKind::SwitchInt {
        targets, otherwise, ..
    } = kind
    else {
        unreachable!("tests are switches")
    };
    let found = targets.iter().find(|&&(v, _)| v == value);
    found.map_or(*otherwise, |&(_, to)| to)
}

/// Counts reads of each local across all statements and terminators.
pub(crate) fn local_reads(body: &Body) -> Vec<u32> {
    fn record_place(reads: &mut [u32], place: &Place) {
        reads[place.local.index()] += 1;
        for index in place.index_locals() {
            reads[index.index()] += 1;
        }
    }
    fn record_operand(reads: &mut [u32], operand: &Operand) {
        if let Operand::Copy(place) | Operand::Move(place) = operand {
            record_place(reads, place);
        }
    }
    let mut reads = vec![0u32; body.locals.len()];
    for data in body.blocks.values() {
        for statement in &data.statements {
            match &statement.kind {
                StatementKind::Assign(dest, rvalue) => {
                    if !dest.projection.is_empty() {
                        record_place(&mut reads, dest);
                    }
                    match rvalue {
                        Rvalue::Ref { place, .. }
                        | Rvalue::Discriminant(place)
                        | Rvalue::DiscriminantForDrop(place)
                        | Rvalue::Len { place, .. } => record_place(&mut reads, place),
                        _ => {}
                    }
                    for op in rvalue.operands() {
                        record_operand(&mut reads, op);
                    }
                }
                StatementKind::PlaceMention(place) => record_place(&mut reads, place),
                StatementKind::StorageDead(_) => {}
            }
        }
        match &data.terminator.kind {
            TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
                if !dest.projection.is_empty() {
                    record_place(&mut reads, dest);
                }
            }
            TerminatorKind::Drop { place, .. } => record_place(&mut reads, place),
            _ => {}
        }
        for op in data.terminator.kind.operands() {
            record_operand(&mut reads, op);
        }
    }
    reads
}

/// Removes unreachable basic blocks and compacts block indices densely,
/// remapping terminator targets, unwind cleanup edges, and block-keyed tables.
pub(crate) fn compact_cfg(body: &mut Body) {
    let count = body.blocks.len();
    if count <= 1 {
        return;
    }
    let mut reachable = vec![false; count];
    let mut stack = vec![Body::entry()];
    while let Some(block) = stack.pop() {
        if std::mem::replace(&mut reachable[block.index()], true) {
            continue;
        }
        stack.extend(body.blocks[block].terminator.successors());
    }
    let mut remap: Vec<Option<BasicBlock>> = vec![None; count];
    let mut kept = 0u32;
    for (index, &live) in reachable.iter().enumerate() {
        if live {
            remap[index] = Some(BasicBlock::from_raw(kept));
            kept += 1;
        }
    }
    if kept as usize == count {
        return;
    }
    let map = |bb: BasicBlock| remap[bb.index()].expect("reachable block has successor in remap");
    let old_blocks = std::mem::take(&mut body.blocks);
    for (bb, mut data) in old_blocks.into_values().enumerate() {
        if !reachable[bb] {
            continue;
        }
        match &mut data.terminator.kind {
            TerminatorKind::Goto(target)
            | TerminatorKind::Drop { target, .. }
            | TerminatorKind::Assert { target, .. } => *target = map(*target),
            TerminatorKind::Call { target, .. } | TerminatorKind::CallIndirect { target, .. } => {
                if let Some(target) = target {
                    *target = map(*target);
                }
            }
            TerminatorKind::SwitchInt {
                targets, otherwise, ..
            } => {
                for (_, target) in targets {
                    *target = map(*target);
                }
                *otherwise = map(*otherwise);
            }
            TerminatorKind::Return
            | TerminatorKind::UnwindResume
            | TerminatorKind::UnwindTerminate
            | TerminatorKind::Unreachable => {}
        }
        if let UnwindAction::Cleanup(target) = &mut data.terminator.unwind {
            *target = map(*target);
        }
        body.blocks.alloc(data);
    }
    let old_spans = std::mem::take(&mut body.fn_spans);
    for (bb, span) in old_spans {
        if let Some(new_bb) = remap[bb.index()] {
            body.fn_spans.insert(new_bb, span);
        }
    }
    let old_regions = std::mem::take(&mut body.call_regions);
    for (bb, regions) in old_regions.into_entries() {
        if let Some(new_bb) = remap[bb.index()] {
            body.call_regions.insert(new_bb, regions);
        }
    }
}

/// The locals that can change through a pointer.
fn borrowed_locals(body: &Body) -> Vec<bool> {
    let mut borrowed: Vec<bool> = (body.locals.values())
        .map(|local| matches!(local.kind, LocalKind::Static(_)))
        .collect();
    for data in body.blocks.values() {
        for statement in &data.statements {
            if let StatementKind::Assign(_, Rvalue::Ref { place, .. }) = &statement.kind {
                borrowed[place.local.index()] = true;
            }
        }
    }
    borrowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlockData, LocalDecl, Statement, Terminator};
    use flux_hir::StructId;
    use flux_syntax::TextRange;
    use flux_ty::{IntTy, Ty};

    fn term(kind: TerminatorKind) -> Terminator {
        Terminator {
            unwind: UnwindAction::Unreachable,
            kind,
            range: TextRange::default(),
        }
    }

    #[test]
    fn test_requires_single_use_tag_before_marking_only() {
        let mut body = Body::empty(None);
        let enum_local = body.locals.alloc(LocalDecl {
            ty: Ty::int(IntTy::U8),
            kind: LocalKind::Param,
        });
        let tag = body.locals.alloc(LocalDecl {
            ty: Ty::int(IntTy::Isize),
            kind: LocalKind::Temp,
        });
        let copy = body.locals.alloc(LocalDecl {
            ty: Ty::int(IntTy::Isize),
            kind: LocalKind::Temp,
        });
        let b0 = body.blocks.alloc(BasicBlockData {
            statements: vec![Statement {
                kind: StatementKind::Assign(tag.into(), Rvalue::Discriminant(enum_local.into())),
                range: TextRange::default(),
            }],
            terminator: term(TerminatorKind::SwitchInt {
                discr: Operand::Copy(tag.into()),
                targets: vec![(0, BasicBlock::from_raw(1))],
                otherwise: BasicBlock::from_raw(2),
                variants: Some(StructId::from_raw(0)),
            }),
        });
        // bb1 reads `tag` a second time, so bb0 must NOT be marked `only`.
        body.blocks.alloc(BasicBlockData {
            statements: vec![Statement {
                kind: StatementKind::Assign(copy.into(), Rvalue::Use(Operand::Copy(tag.into()))),
                range: TextRange::default(),
            }],
            terminator: term(TerminatorKind::Return),
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::Return),
        });
        let borrowed = borrowed_locals(&body);
        let reads = local_reads(&body);
        let found = test(&body, b0, &borrowed, &reads).expect("discriminant test block");
        assert!(
            !found.only,
            "block whose tag local is read elsewhere must not be skippable"
        );
    }

    #[test]
    fn compact_cfg_removes_dead_blocks_and_remaps_targets_and_spans() {
        let mut body = Body::empty(None);
        // bb0 -> bb2 (bb1 is unreachable), bb2 unwinds to bb4 (bb3 is unreachable).
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::Goto(BasicBlock::from_raw(2))),
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::Unreachable),
        });
        let mut bb2_term = term(TerminatorKind::Drop {
            place: crate::Local::from_raw(0).into(),
            target: BasicBlock::from_raw(5),
        });
        bb2_term.unwind = UnwindAction::Cleanup(BasicBlock::from_raw(4));
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: bb2_term,
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::Unreachable),
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::UnwindResume),
        });
        body.blocks.alloc(BasicBlockData {
            statements: Vec::new(),
            terminator: term(TerminatorKind::Return),
        });
        body.fn_spans.insert(BasicBlock::from_raw(2), 42);
        body.fn_spans.insert(BasicBlock::from_raw(3), 99);

        compact_cfg(&mut body);
        // Reachable blocks: old 0 -> 0, old 2 -> 1, old 4 -> 2, old 5 -> 3.
        assert_eq!(body.blocks.len(), 4);
        assert_eq!(
            body.blocks[BasicBlock::from_raw(0)].terminator.kind,
            TerminatorKind::Goto(BasicBlock::from_raw(1))
        );
        assert_eq!(
            body.blocks[BasicBlock::from_raw(1)].terminator.unwind,
            UnwindAction::Cleanup(BasicBlock::from_raw(2))
        );
        assert!(matches!(
            body.blocks[BasicBlock::from_raw(1)].terminator.kind,
            TerminatorKind::Drop { target, .. } if target == BasicBlock::from_raw(3)
        ));
        assert_eq!(body.fn_spans.get(&BasicBlock::from_raw(1)), Some(&42));
        assert_eq!(body.fn_spans.len(), 1);
    }
}
