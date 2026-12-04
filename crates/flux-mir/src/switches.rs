//! Joins the discriminant tests of a `match` into one switch.
//!
//! Each arm tests its own pattern, so the arms of a `match` on an enum read
//! its discriminant one after another, and finding the last arm's variant
//! takes as many branches as there are arms.

use crate::{BasicBlock, Body, LocalKind, Operand, Place, Rvalue, StatementKind, TerminatorKind};

/// The fewest tests worth a switch of their own.
const MIN_TESTS: usize = 4;

/// A block that ends by testing the variant of `place`.
struct Test {
    place: Place,
    /// The block does nothing else, so a jump to it may skip it.
    only: bool,
}

/// The test at the end of `block`. The local that holds its discriminant is
/// the switch's own: nothing else reads it.
fn test(body: &Body, block: BasicBlock) -> Option<Test> {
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
            only: before.is_empty(),
        }),
        _ => None,
    }
}

/// The variants known at the start of each block: those its one way in
/// tested, whose places nothing has changed since.
type Known = Vec<(Place, u128)>;

pub(crate) fn join(body: &mut Body) {
    let tests: Vec<Option<Test>> = (0..body.blocks.len())
        .map(|i| test(body, BasicBlock::from_raw(i as u32)))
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
    let borrowed = borrowed_locals(body);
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
