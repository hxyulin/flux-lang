//! Drop elaboration: deciding which drops run.
//!
//! [`build`](crate::build) drops every binding and temporary whose type
//! needs it where its scope ends, and every place before it is
//! overwritten, whether or not it still holds a value then. Here each
//! drop is matched against what may be initialized at it, as rustc's
//! `ElaborateDrops` does, with the [`init`](crate::init) analysis over
//! the dropped locals, where a drop moves out of its place:
//!
//! - A value moved out on every path is not dropped: the drop goes.
//! - One initialized on every path is dropped as it is.
//! - One moved out on some paths only gets a *drop flag*, a `bool`
//!   local that is set where it is assigned and cleared where it is
//!   moved, and is dropped if the flag is set.
//! - One with some fields moved out is dropped field by field, each as
//!   above; a struct with a `Drop` impl cannot be (E0509), so it is
//!   dropped whole or not at all. An enum with fields of a variant moved
//!   out drops the fields of the variant it holds, which it tests.
//!
//! What remains are drops of initialized values, which code generation
//! expands into calls of `Drop::drop` ([`mono::expand_drops`](crate::mono::expand_drops)).

use std::cell::OnceCell;
use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};

use flux_hir::{Diagnostic, ItemTree};
use flux_ty::{Predicate, Projection, Signatures, Ty, TyKind};

use crate::init::{
    EntryStates, Event, MovePaths, State, analyze, statement_events, terminator_events,
};
use crate::{
    BasicBlock, BasicBlockData, Body, Constant, Local, LocalDecl, LocalKind, Operand, Place,
    PlaceTy, ProjectionElem, Rvalue, Statement, StatementKind, Terminator, TerminatorKind,
};

/// A drop to run: of `place`, if every move path flag in `flags` says so,
/// and if each enum place holds its variant.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    place: Place,
    flags: Vec<usize>,
    variants: Vec<(Place, u32)>,
}

/// Elaborates `body`'s drops; `env` is its elaborated bounds, for what
/// needs dropping. The drops that may run code are those of values
/// that may be held when dropped, or with `precise`, those elaboration
/// keeps (rustc's `const_precise_live_drops`).
pub(crate) fn elaborate(
    body: &mut Body,
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    projections: &[Projection],
    precise: bool,
    dropless_spreads: &FxHashSet<Local>,
) {
    let unwinding = body.has_unwind();
    // Constant evaluation reports a panic without unwinding. Cleanup-only
    // drops must not cause E0493 in otherwise valid const functions.
    let normal = unwinding.then(|| {
        let mut reached = vec![false; body.blocks.len()];
        let mut pending = vec![Body::entry()];
        while let Some(block) = pending.pop() {
            if std::mem::replace(&mut reached[block.index()], true) {
                continue;
            }
            pending.extend(body.blocks[block].terminator.kind.successors());
        }
        reached
    });
    let checks_const_drop = |block: BasicBlock, place: &Place| {
        normal.as_ref().is_none_or(|reached| reached[block.index()])
            && (place.has_deref() || !dropless_spreads.contains(&place.local))
    };
    let place_ty = |body: &Body, place: &Place| {
        PlaceTy::from(body.locals[place.local].ty).project_path(&place.projection, sigs, |ty| {
            flux_solve::traits::normalize_with_memberships(items, sigs, projections, env, ty)
        })
    };
    let mut roots = FxHashSet::default();
    for data in body.blocks.values() {
        if let TerminatorKind::Drop { place, .. } = &data.terminator.kind
            && !place.has_deref()
        {
            roots.insert(place.local);
        }
    }
    if roots.is_empty() {
        // Only drops through pointers, which always find a value.
        body.live_drops = body
            .blocks
            .iter()
            .filter_map(|(block, data)| match &data.terminator.kind {
                TerminatorKind::Drop { place, .. } if checks_const_drop(block, place) => {
                    Some((data.terminator.range, place_ty(body, place)))
                }
                _ => None,
            })
            .collect();
        return;
    }
    let paths = MovePaths::new(body, sigs, |local| roots.contains(&local));
    let entry = analyze(body, &paths, true);
    // Each drop asks again for the types of the paths it opens.
    let known = std::cell::RefCell::new(rustc_hash::FxHashMap::default());
    let needs_drop = |ty| {
        if let Some(&found) = known.borrow().get(&ty) {
            return found;
        }
        let found = flux_solve::traits::needs_drop(items, sigs, env, ty);
        known.borrow_mut().insert(ty, found);
        found
    };

    // What each drop becomes, and the flags that takes.
    let mut plans: Vec<(BasicBlock, usize, Vec<Step>)> = Vec::new();
    let mut flagged: BTreeMap<usize, Local> = BTreeMap::new();
    let mut state = State::new(paths.paths.len());
    let variant_tests = OnceCell::new();
    for (block, data) in body.blocks.iter() {
        let TerminatorKind::Drop { place, .. } = &data.terminator.kind else {
            continue;
        };
        let ty = place_ty(body, place);
        let live = (data.terminator.range, ty);
        let Some((path, false)) = paths.find(place) else {
            if checks_const_drop(block, place) {
                body.live_drops.push(live);
            }
            continue;
        };
        let mut steps = Vec::new();
        if entry.load(block.index(), &mut state) {
            for statement in &data.statements {
                for event in statement_events(&statement.kind) {
                    paths.apply(&mut state, &event, true);
                }
            }
            if checks_const_drop(block, place)
                && !precise
                && paths.subtree(path).any(|p| state.maybe_held[p])
            {
                body.live_drops.push(live);
            }
            let mut open = Open {
                body,
                block,
                entry: &entry,
                variant_tests: &variant_tests,
                paths: &paths,
                state: &state,
                items,
                sigs,
                needs_drop: &needs_drop,
                steps: &mut steps,
                variants: Vec::new(),
                guard_flags: Vec::new(),
            };
            open.drop(path, place.clone(), ty);
            if checks_const_drop(block, place) && precise && !steps.is_empty() {
                body.live_drops.push(live);
            }
        }
        for step in &steps {
            for &flag in &step.flags {
                flagged.insert(flag, Local::from_raw(0));
            }
        }
        plans.push((block, path, steps));
    }
    for local in flagged.values_mut() {
        *local = body.locals.alloc(LocalDecl {
            ty: Ty::BOOL,
            kind: LocalKind::Temp,
        });
    }

    set_flags(body, &paths, &flagged);

    // Rewrite the drops.
    let mut dead = Vec::new();
    for (block, path, steps) in plans {
        if unwinding {
            if steps.is_empty() {
                dead.push(block);
            }
            UnwindDrops {
                body,
                paths: &paths,
                flagged: &flagged,
                sigs,
                items,
            }
            .rewrite(block, path, &steps);
            continue;
        }
        let data = &body.blocks[block];
        let range = data.terminator.range;
        let TerminatorKind::Drop { place, target } = data.terminator.kind.clone() else {
            unreachable!("planned for drops")
        };
        if steps.is_empty() {
            body.blocks[block].terminator.kind = TerminatorKind::Goto(target);
            dead.push(block);
            continue;
        }
        let resets: Vec<Statement> = paths
            .subtree(path)
            .filter_map(|p| flagged.get(&p))
            .map(|&flag| set(flag, false, range))
            .collect();
        let whole = Step {
            place: place.clone(),
            flags: Vec::new(),
            variants: Vec::new(),
        };
        if resets.is_empty() && steps.len() == 1 && steps[0] == whole {
            continue;
        }
        let mut next = target;
        if !resets.is_empty() {
            next = push(body, resets, TerminatorKind::Goto(target), range);
        }
        for (i, step) in steps.into_iter().enumerate().rev() {
            let mut kind = TerminatorKind::Drop {
                place: step.place,
                target: next,
            };
            let mut statements = Vec::new();
            for flag in step.flags.into_iter().rev() {
                let drop_block = push(body, Vec::new(), kind, range);
                kind = TerminatorKind::SwitchInt {
                    discr: Operand::Copy(flagged[&flag].into()),
                    targets: vec![(0, next)],
                    otherwise: drop_block,
                    variants: None,
                };
            }
            // The innermost enum's test last, the outermost's first.
            for (enum_place, variant) in step.variants.into_iter().rev() {
                let ty = body.place_ty(&enum_place, sigs);
                let TyKind::Adt(adt, _) = ty.kind() else {
                    continue;
                };
                let test_block = push(body, std::mem::take(&mut statements), kind, range);
                let discriminant = body.locals.alloc(LocalDecl {
                    ty: Ty::int(flux_ty::discriminant_ty(items, adt.strukt)),
                    kind: LocalKind::Temp,
                });
                statements.push(Statement {
                    kind: StatementKind::Assign(
                        discriminant.into(),
                        Rvalue::DiscriminantForDrop(enum_place),
                    ),
                    range,
                });
                kind = TerminatorKind::SwitchInt {
                    discr: Operand::Copy(discriminant.into()),
                    targets: vec![(u128::from(variant), test_block)],
                    otherwise: next,
                    variants: Some(adt.strukt),
                };
            }
            if i == 0 {
                body.blocks[block].statements.extend(statements);
                body.blocks[block].terminator.kind = kind;
            } else {
                next = push(body, statements, kind, range);
            }
        }
    }

    // Each flag starts as its local does: set for a parameter.
    let inits = flagged.iter().map(|(&path, &flag)| {
        let param = body.is_param(paths.paths[path].local);
        set(flag, param, Default::default())
    });
    let inits: Vec<Statement> = inits.collect();
    let entry_block = &mut body.blocks[Body::entry()];
    entry_block.statements.splice(0..0, inits);

    merge_dead(body, &dead);
}

/// Transfers a source drop's ownership into a guarded normal/cleanup ladder.
/// Snapshots keep a shared aggregate flag available to every remaining field
/// after the original ownership flags have been cleared before the first drop.
struct UnwindDrops<'a> {
    body: &'a mut Body,
    paths: &'a MovePaths,
    flagged: &'a BTreeMap<usize, Local>,
    sigs: &'a Signatures,
    items: &'a ItemTree,
}

impl UnwindDrops<'_> {
    fn rewrite(&mut self, block: BasicBlock, path: usize, steps: &[Step]) {
        use crate::UnwindAction;
        let term = self.body.blocks[block].terminator.clone();
        let TerminatorKind::Drop { target, .. } = term.kind else {
            unreachable!("planned drop")
        };
        let range = term.range;
        let mut snapshots = BTreeMap::new();
        for step in steps {
            for &flag in &step.flags {
                snapshots.entry(flag).or_insert_with(|| {
                    self.body.locals.alloc(LocalDecl {
                        ty: Ty::BOOL,
                        kind: LocalKind::Temp,
                    })
                });
            }
        }
        let mut prefix: Vec<Statement> = snapshots
            .iter()
            .map(|(path, &snapshot)| Statement {
                kind: StatementKind::Assign(
                    snapshot.into(),
                    Rvalue::Use(Operand::Copy(self.flagged[path].into())),
                ),
                range,
            })
            .collect();
        prefix.extend(
            self.paths
                .subtree(path)
                .filter_map(|p| self.flagged.get(&p))
                .map(|&flag| set(flag, false, range)),
        );
        let mut cleanup = match term.unwind {
            UnwindAction::Cleanup(block) => Some(block),
            UnwindAction::Continue if !steps.is_empty() => Some(push(
                self.body,
                Vec::new(),
                TerminatorKind::UnwindResume,
                range,
            )),
            UnwindAction::Continue | UnwindAction::Unreachable | UnwindAction::Terminate => None,
        };
        let mut normal = target;
        for (index, step) in steps.iter().enumerate().rev() {
            let unwind = cleanup.map(UnwindAction::Cleanup).unwrap_or(term.unwind);
            normal = self.step(step, &snapshots, normal, unwind, range);
            if index != 0
                && let Some(next) = cleanup
            {
                cleanup = Some(self.step(step, &snapshots, next, UnwindAction::Terminate, range));
            }
        }
        let data = &mut self.body.blocks[block];
        data.statements.extend(prefix);
        data.terminator.kind = TerminatorKind::Goto(normal);
        data.terminator.unwind = UnwindAction::Unreachable;
    }

    fn step(
        &mut self,
        step: &Step,
        snapshots: &BTreeMap<usize, Local>,
        target: BasicBlock,
        unwind: crate::UnwindAction,
        range: flux_syntax::TextRange,
    ) -> BasicBlock {
        let mut next = push(
            self.body,
            Vec::new(),
            TerminatorKind::Drop {
                place: step.place.clone(),
                target,
            },
            range,
        );
        self.body.blocks[next].terminator.unwind = unwind;
        for (place, variant) in step.variants.iter().rev() {
            let TyKind::Adt(adt, _) = self.body.place_ty(place, self.sigs).kind() else {
                continue;
            };
            let discriminant = self.body.locals.alloc(LocalDecl {
                ty: Ty::int(flux_ty::discriminant_ty(self.items, adt.strukt)),
                kind: LocalKind::Temp,
            });
            next = push(
                self.body,
                vec![Statement {
                    kind: StatementKind::Assign(
                        discriminant.into(),
                        Rvalue::DiscriminantForDrop(place.clone()),
                    ),
                    range,
                }],
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(discriminant.into()),
                    targets: vec![(u128::from(*variant), next)],
                    otherwise: target,
                    variants: Some(adt.strukt),
                },
                range,
            );
        }
        for &flag in step.flags.iter().rev() {
            next = push(
                self.body,
                Vec::new(),
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(snapshots[&flag].into()),
                    targets: vec![(0, target)],
                    otherwise: next,
                    variants: None,
                },
                range,
            );
        }
        next
    }
}

/// Local CFG facts used to narrow drops following pattern tests.
struct VariantTests {
    predecessor: Vec<Option<BasicBlock>>,
    borrowed: FxHashSet<Local>,
    dead_drops: Option<Vec<bool>>,
}

impl VariantTests {
    fn new(body: &Body, elaborating: Option<(&MovePaths, &EntryStates)>) -> Self {
        let mut predecessor = vec![None; body.blocks.len()];
        let mut seen = vec![false; body.blocks.len()];
        let mut borrowed = FxHashSet::default();
        let mut dead_drops = elaborating.map(|_| vec![false; body.blocks.len()]);
        let mut state = elaborating.map(|(paths, _)| State::new(paths.paths.len()));
        for block in crate::lint::reverse_postorder(body) {
            let data = &body.blocks[block];
            for statement in &data.statements {
                if let StatementKind::Assign(_, Rvalue::Ref { place, .. }) = &statement.kind
                    && !place.has_deref()
                {
                    borrowed.insert(place.local);
                }
            }
            if let Some((paths, entry)) = elaborating
                && let Some(state) = &mut state
                && let Some(dead_drops) = &mut dead_drops
                && let TerminatorKind::Drop { place, .. } = &data.terminator.kind
                && let Some((path, false)) = paths.find(place)
                && entry.load(block.index(), state)
            {
                for statement in &data.statements {
                    for event in statement_events(&statement.kind) {
                        paths.apply(state, &event, true);
                    }
                }
                dead_drops[block.index()] = paths.subtree(path).all(|p| !state.maybe_held[p]);
            }
            for next in data.terminator.successors() {
                predecessor[next.index()] =
                    (!std::mem::replace(&mut seen[next.index()], true)).then_some(block);
            }
        }
        predecessor[Body::entry().index()] = None;
        Self {
            predecessor,
            borrowed,
            dead_drops,
        }
    }

    /// The active variant on a straight-line path from a pattern test.
    /// A borrowed local may change through an alias even without a MIR write.
    fn active(&self, body: &Body, mut block: BasicBlock, place: &Place) -> Option<u32> {
        if self.borrowed.contains(&place.local)
            || place
                .projection
                .iter()
                .any(|elem| !matches!(elem, ProjectionElem::Field(_) | ProjectionElem::Downcast(_)))
        {
            return None;
        }
        for _ in 0..32 {
            if body.blocks[block]
                .statements
                .iter()
                .any(|statement| match &statement.kind {
                    StatementKind::Assign(dest, value) => {
                        dest.local == place.local
                            || dest.projection.iter().any(|part| {
                                matches!(part, ProjectionElem::Deref | ProjectionElem::BoxDeref)
                            })
                            || matches!(value, Rvalue::InlineAsm { .. })
                    }
                    StatementKind::StorageDead(local) => *local == place.local,
                    StatementKind::PlaceMention(_) => false,
                })
            {
                return None;
            }
            let pred = self.predecessor[block.index()]?;
            let data = &body.blocks[pred];
            if data.terminator.unwind == crate::UnwindAction::Cleanup(block) {
                return None;
            }
            match &data.terminator.kind {
                TerminatorKind::SwitchInt {
                    discr,
                    targets,
                    variants,
                    ..
                } => {
                    if variants.is_some()
                        && let Operand::Copy(discr) = discr
                        && let Some(Statement {
                            kind: StatementKind::Assign(dest, Rvalue::Discriminant(tested)),
                            ..
                        }) = data.statements.last()
                        && dest == discr
                        && dest.projection.is_empty()
                        && dest.local != place.local
                        && tested == place
                    {
                        return targets.iter().find_map(|&(variant, target)| {
                            (target == block).then_some(variant as u32)
                        });
                    } else if self.dead_drops.is_some() {
                        return None;
                    }
                }
                TerminatorKind::Goto(_) => {}
                // On the normal return edge, a call can change this unborrowed
                // local only by moving it or assigning its destination.
                TerminatorKind::Call { args, dest, .. }
                    if self.dead_drops.is_none()
                        && dest.local != place.local
                        && !args.iter().any(
                            |arg| matches!(arg, Operand::Move(moved) if moved.local == place.local),
                        ) => {}
                TerminatorKind::Drop { .. }
                    if self
                        .dead_drops
                        .as_ref()
                        .is_some_and(|dead| dead[pred.index()]) => {}
                _ => return None,
            }
            block = pred;
        }
        None
    }
}

/// Removes runtime drops whose active variants have no destructor work.
/// Call after borrow and const checking, which still see the original drops.
pub(super) fn prune_trivial_variant_drops(items: &ItemTree, sigs: &Signatures, body: &mut Body) {
    let known = KnownDropVariants {
        items,
        sigs,
        body,
        tests: OnceCell::new(),
    };
    let mut dead = Vec::new();
    for (block, data) in body.blocks.iter() {
        if let TerminatorKind::Drop { place, target } = &data.terminator.kind
            && !place.has_deref()
        {
            let ty = body.place_ty(place, sigs);
            if (matches!(ty.kind(), TyKind::Tuple(_))
                || matches!(ty.kind(), TyKind::Adt(adt, _) if sigs.is_enum(adt.strukt)))
                && known.trivial(block, place, ty, 4)
            {
                dead.push((block, *target));
            }
        }
    }
    for &(block, target) in &dead {
        let terminator = &mut body.blocks[block].terminator;
        terminator.kind = TerminatorKind::Goto(target);
        terminator.unwind = crate::UnwindAction::Unreachable;
    }
    merge_dead(
        body,
        &dead.into_iter().map(|(block, _)| block).collect::<Vec<_>>(),
    );
}

struct KnownDropVariants<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    body: &'a Body,
    tests: OnceCell<VariantTests>,
}

impl KnownDropVariants<'_> {
    fn trivial(&self, block: BasicBlock, place: &Place, ty: Ty, depth: usize) -> bool {
        if !flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty) {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let (place, fields) = match ty.kind() {
            TyKind::Tuple(fields) => (place.clone(), fields),
            TyKind::Adt(adt, _)
                if self.sigs.is_enum(adt.strukt)
                    && flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt)
                        .is_none() =>
            {
                let Some(active) = self
                    .tests
                    .get_or_init(|| VariantTests::new(self.body, None))
                    .active(self.body, block, place)
                else {
                    return false;
                };
                let Some(fields) = flux_solve::variant_fields(self.sigs, ty, active) else {
                    return false;
                };
                (place.downcast(active), fields)
            }
            _ => return false,
        };
        fields.iter().enumerate().all(|(index, &field)| {
            self.trivial(block, &place.field(index as u32), field, depth - 1)
        })
    }
}

/// Decides how to drop a place from what may be initialized of it.
struct Open<'a> {
    body: &'a Body,
    block: BasicBlock,
    entry: &'a EntryStates,
    variant_tests: &'a OnceCell<VariantTests>,
    paths: &'a MovePaths,
    state: &'a State,
    items: &'a ItemTree,
    sigs: &'a Signatures,
    needs_drop: &'a dyn Fn(Ty) -> bool,
    steps: &'a mut Vec<Step>,
    /// The enums, and their variants, the places dropped are inside of.
    variants: Vec<(Place, u32)>,
    /// Additional overlapping move-path flags that must all be set for a drop.
    guard_flags: Vec<usize>,
}

impl Open<'_> {
    fn step(&mut self, place: Place, flag: Option<usize>) {
        let mut flags = self.guard_flags.clone();
        if let Some(flag) = flag
            && !flags.contains(&flag)
        {
            flags.push(flag);
        }
        self.steps.push(Step {
            place,
            flags,
            variants: self.variants.clone(),
        });
    }

    /// Drops `place`, of type `ty`, whose move path is `path`.
    fn drop(&mut self, path: usize, place: Place, ty: Ty) {
        if self.paths.subtree(path).all(|p| !self.state.maybe_held[p]) {
            return;
        }
        if self
            .paths
            .subtree(path)
            .all(|p| !self.state.maybe_uninit[p])
        {
            self.step(place, None);
            return;
        }
        let has_drop_impl = match ty.kind() {
            TyKind::Adt(adt, _) => {
                flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt).is_some()
            }
            _ => false,
        };
        let has_children = self.paths.children(path).next().is_some();
        // A `Box` whose contents are moved out of, wholly or in part:
        // what is left of them, then its memory, through its field
        // (`Unique`, whose `Drop` frees it), but not its own `Drop`,
        // which would drop the contents, as rustc's drop elaboration
        // frees a box.
        if let Some(pointee) = flux_solve::box_pointee(ty)
            && let Some(contents) = self
                .paths
                .children(path)
                .find(|&c| self.paths.paths[c].fields.last() == Some(&ProjectionElem::BoxDeref))
        {
            if (self.needs_drop)(pointee) {
                self.drop(contents, place.project(ProjectionElem::BoxDeref), pointee);
            }
            let memory = place.field(0);
            if !self.state.maybe_held[path] {
                // Nothing of the box is left.
            } else if !self.state.maybe_uninit[path] {
                self.step(memory, None);
            } else {
                self.step(memory, Some(path));
            }
            return;
        }
        if let (Some(variants), false, false) = (
            flux_solve::variants(self.sigs, ty),
            !has_children,
            has_drop_impl,
        ) {
            let active = self
                .variant_tests
                .get_or_init(|| VariantTests::new(self.body, Some((self.paths, self.entry))))
                .active(self.body, self.block, &place);
            // Each variant's fields, if it is the one the enum holds.
            for (v, fields) in variants.into_iter().enumerate() {
                let v = v as u32;
                if active.is_some_and(|active| active != v) {
                    continue;
                }
                let child = self.paths.children(path).find(|&c| {
                    self.paths.paths[c].fields.last() == Some(&ProjectionElem::Downcast(v))
                });
                if active.is_none() {
                    self.variants.push((place.clone(), v));
                }
                self.fields(child.unwrap_or(path), path, &place.downcast(v), fields);
                if active.is_none() {
                    self.variants.pop();
                }
            }
            return;
        }
        // An array some of whose elements a slice pattern moved out (or
        // borrowed): as rustc's `open_drop_for_array`, the runs of elements
        // without paths of their own and those with, last run first, each
        // run's elements in order.
        if let (TyKind::Array(elem, len), false) = (ty.kind(), !has_children) {
            if !(self.needs_drop)(elem) {
                return;
            }
            let Some(n) = len.as_usize() else {
                if self.state.maybe_held[path] {
                    self.step(place, self.state.maybe_uninit[path].then_some(path));
                }
                return;
            };
            let n = n as u32;
            let children_of = |paths: &MovePaths, i: u32| -> Vec<usize> {
                paths
                    .children(path)
                    .filter(|&c| match paths.paths[c].fields.last() {
                        Some(&ProjectionElem::ConstantIndex {
                            offset, from_end, ..
                        }) => {
                            if from_end {
                                offset <= n && n - offset == i
                            } else {
                                offset == i
                            }
                        }
                        Some(&ProjectionElem::Subslice {
                            from, to, from_end, ..
                        }) => {
                            let end = if from_end { n.saturating_sub(to) } else { to };
                            from <= i && i < end
                        }
                        _ => false,
                    })
                    .collect()
            };
            enum Run {
                Drop(u32, u32),
                Keep(u32, Vec<usize>),
            }
            let mut runs = Vec::new();
            let (mut dropping, mut start) = (true, 0);
            for i in 0..n {
                let matching = children_of(self.paths, i);
                if dropping && !matching.is_empty() {
                    runs.push(Run::Drop(start, i));
                    dropping = false;
                } else if !dropping && matching.is_empty() {
                    dropping = true;
                    start = i;
                }
                if !matching.is_empty() {
                    runs.push(Run::Keep(i, matching));
                }
            }
            if dropping {
                runs.push(Run::Drop(start, n));
            }
            let element = |i: u32| {
                let projection = place.projection.appended(ProjectionElem::ConstantIndex {
                    offset: i,
                    min_length: n,
                    from_end: false,
                });
                Place {
                    local: place.local,
                    projection,
                }
            };
            for run in runs.into_iter().rev() {
                match run {
                    Run::Keep(i, matching) => {
                        if matching.len() == 1 {
                            self.drop(matching[0], element(i), elem);
                        } else if matching
                            .iter()
                            .all(|&c| self.paths.subtree(c).any(|p| self.state.maybe_held[p]))
                        {
                            // Multiple overlapping paths (e.g. `ConstantIndex` and
                            // `Subslice`) cover element `i`: it stays held only if
                            // none of the covering paths moved it.
                            let primary = matching
                                .iter()
                                .copied()
                                .find(|&c| self.paths.children(c).next().is_some())
                                .unwrap_or(matching[0]);
                            let saved = self.guard_flags.len();
                            for &c in &matching {
                                if c != primary
                                    && self.state.maybe_uninit[c]
                                    && !self.guard_flags.contains(&c)
                                {
                                    self.guard_flags.push(c);
                                }
                            }
                            self.drop(primary, element(i), elem);
                            self.guard_flags.truncate(saved);
                        }
                    }
                    Run::Drop(from, to) => {
                        for i in from..to {
                            if !self.state.maybe_held[path] {
                                break;
                            }
                            let flag = self.state.maybe_uninit[path].then_some(path);
                            self.step(element(i), flag);
                        }
                    }
                }
            }
            return;
        }
        let fields = flux_solve::fields(self.sigs, ty);
        let (Some(fields), false, false) = (fields, !has_children, has_drop_impl) else {
            self.step(place, Some(path));
            return;
        };
        self.fields(path, path, &place, fields);
    }

    /// Drops the fields of `place`, whose types are `fields`: those with
    /// move paths below `path` by theirs, the others by `owner`'s own
    /// state, which only it and its ancestors change.
    fn fields(&mut self, path: usize, owner: usize, place: &Place, fields: &[Ty]) {
        for (i, &field_ty) in fields.iter().enumerate() {
            if !(self.needs_drop)(field_ty) {
                continue;
            }
            let field = place.field(i as u32);
            let child = self.paths.children(path).find(|&c| {
                self.paths.paths[c].fields.last() == Some(&ProjectionElem::Field(i as u32))
            });
            match child {
                Some(child) => self.drop(child, field, field_ty),
                None if !self.state.maybe_held[owner] => {}
                None if !self.state.maybe_uninit[owner] => self.step(field, None),
                None => self.step(field, Some(owner)),
            }
        }
    }
}

fn set(flag: Local, value: bool, range: flux_syntax::TextRange) -> Statement {
    Statement {
        kind: StatementKind::Assign(
            flag.into(),
            Rvalue::Use(Operand::Const(Constant::Bool(value))),
        ),
        range,
    }
}

fn push(
    body: &mut Body,
    statements: Vec<Statement>,
    kind: TerminatorKind,
    range: flux_syntax::TextRange,
) -> BasicBlock {
    body.blocks.alloc(BasicBlockData {
        statements,
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind,
            range,
        },
    })
}

/// Keeps each flag in step with its path: set where it, or a place
/// containing it, is assigned, and cleared where one is moved out of or
/// goes out of scope. Drops clear theirs where they are rewritten.
fn set_flags(body: &mut Body, paths: &MovePaths, flagged: &BTreeMap<usize, Local>) {
    if flagged.is_empty() {
        return;
    }
    // The flags an event sets or clears.
    let effects = |event: &Event| -> Vec<Statement> {
        let (path, value) = match *event {
            Event::Assign(place) => match paths.find(place) {
                Some((path, false)) => (path, true),
                _ => return Vec::new(),
            },
            Event::Move(place) => match paths.find(place) {
                Some((path, false)) => (path, false),
                _ => return Vec::new(),
            },
            Event::StorageDead(local) => match paths.find(&local.into()) {
                Some((path, _)) => (path, false),
                None => return Vec::new(),
            },
            Event::Read(_) | Event::Borrow(_) | Event::Drop(_) => return Vec::new(),
        };
        paths
            .subtree(path)
            .filter_map(|p| flagged.get(&p))
            .map(|&flag| set(flag, value, Default::default()))
            .collect()
    };
    let blocks: Vec<BasicBlock> = body.blocks.iter().map(|(b, _)| b).collect();
    for block in blocks {
        let data = &body.blocks[block];
        let mut statements = Vec::with_capacity(data.statements.len());
        for statement in &data.statements {
            statements.push(statement.clone());
            for event in statement_events(&statement.kind) {
                statements.extend(effects(&event).into_iter().map(|s| Statement {
                    range: statement.range,
                    ..s
                }));
            }
        }
        // A call moves its arguments when it starts and assigns its
        // destination when it returns, on the way to its target.
        let range = data.terminator.range;
        let mut on_return = Vec::new();
        for event in terminator_events(&data.terminator.kind) {
            let effects = effects(&event)
                .into_iter()
                .map(|s| Statement { range, ..s });
            match event {
                Event::Assign(_) => on_return.extend(effects),
                _ => statements.extend(effects),
            }
        }
        body.blocks[block].statements = statements;
        if on_return.is_empty() {
            continue;
        }
        if let TerminatorKind::Call {
            target: Some(target),
            ..
        }
        | TerminatorKind::CallIndirect {
            target: Some(target),
            ..
        } = body.blocks[block].terminator.kind
        {
            let returned = push(body, on_return, TerminatorKind::Goto(target), range);
            if let TerminatorKind::Call { target, .. }
            | TerminatorKind::CallIndirect { target, .. } =
                &mut body.blocks[block].terminator.kind
            {
                *target = Some(returned);
            }
        }
    }
}

/// Merges into each of `dead`, a block whose drop went, the block it
/// now goes to, which the drop split off from it.
fn merge_dead(body: &mut Body, dead: &[BasicBlock]) {
    if dead.is_empty() {
        return;
    }
    let mut preds = vec![0u32; body.blocks.len()];
    for data in body.blocks.values() {
        for successor in data.terminator.successors() {
            preds[successor.index()] += 1;
        }
    }
    let dead_set: FxHashSet<BasicBlock> = dead.iter().copied().collect();
    let mut removed = vec![false; body.blocks.len()];
    for &block in dead {
        if removed[block.index()] {
            continue;
        }
        // A run of dead drops merges into its first.
        while let TerminatorKind::Goto(next) = body.blocks[block].terminator.kind {
            if next == block || next == Body::entry() || preds[next.index()] != 1 {
                break;
            }
            let merged = std::mem::replace(
                &mut body.blocks[next],
                BasicBlockData {
                    statements: Vec::new(),
                    terminator: Terminator {
                        unwind: crate::UnwindAction::Unreachable,
                        kind: TerminatorKind::Unreachable,
                        range: Default::default(),
                    },
                },
            );
            removed[next.index()] = true;
            let data = &mut body.blocks[block];
            data.statements.extend(merged.statements);
            data.terminator = merged.terminator;
            // Where a call's `#[track_caller]` location points, its written
            // type-argument regions and the function item it calls go with
            // its terminator.
            match body.fn_spans.remove(&next) {
                Some(span) => body.fn_spans.insert(block, span),
                None => body.fn_spans.remove(&block),
            };
            match body.call_regions.remove(next) {
                Some(regions) => body.call_regions.insert(block, regions),
                None => body.call_regions.remove(block),
            };
            match body.item_callees.remove(next) {
                Some(callee) => body.item_callees.insert(block, callee),
                None => body.item_callees.remove(block),
            };
            if !dead_set.contains(&next) {
                break;
            }
        }
    }
    remove(body, &removed);
}

/// Joins the ends of a function's exits that drop the same locals in the
/// same order.
pub(crate) fn share_exits(body: &mut Body) {
    let mut preds: Vec<Vec<BasicBlock>> = vec![Vec::new(); body.blocks.len()];
    let mut pending = Vec::new();
    for (block, data) in body.blocks.iter() {
        match data.terminator.kind {
            TerminatorKind::Goto(next) | TerminatorKind::Drop { target: next, .. } => {
                preds[next.index()].push(block);
            }
            TerminatorKind::Return => pending.push(block),
            _ => {}
        }
    }
    let mut map: Vec<BasicBlock> = body.blocks.iter().map(|(block, _)| block).collect();
    let mut found: FxHashMap<(Option<Local>, Option<BasicBlock>), Vec<BasicBlock>> =
        FxHashMap::default();
    let mut shared = false;
    while let Some(block) = pending.pop() {
        let data = &mut body.blocks[block];
        retarget(&mut data.terminator.kind, &map);
        let data = &body.blocks[block];
        let key = match &data.terminator.kind {
            TerminatorKind::Drop { place, target } => (Some(place.local), Some(*target)),
            TerminatorKind::Goto(target) => (None, Some(*target)),
            _ => (None, None),
        };
        let same = found.entry(key).or_default();
        let first = same.iter().find(|&&other| {
            let other = &body.blocks[other];
            other.terminator.kind == data.terminator.kind
                && other.terminator.unwind == data.terminator.unwind
                && other.statements == data.statements
        });
        if let Some(&first) = first {
            map[block.index()] = first;
            shared |= matches!(data.terminator.kind, TerminatorKind::Drop { .. });
        } else {
            same.push(block);
        }
        pending.append(&mut preds[block.index()]);
    }
    if !shared {
        return;
    }
    for data in body.blocks.values_mut() {
        retarget(&mut data.terminator.kind, &map);
    }
    let removed: Vec<bool> = (body.blocks.iter())
        .map(|(block, _)| map[block.index()] != block)
        .collect();
    remove(body, &removed);
}

/// Removes the `removed` blocks, which nothing leads to.
fn remove(body: &mut Body, removed: &[bool]) {
    let mut map = vec![BasicBlock::from_raw(0); removed.len()];
    let mut kept = flux_arena::Arena::new();
    let old = std::mem::take(&mut body.blocks);
    for (i, data) in old.into_values().enumerate() {
        if !removed[i] {
            map[i] = kept.alloc(data);
        }
    }
    for data in kept.values_mut() {
        retarget(&mut data.terminator.kind, &map);
        if let crate::UnwindAction::Cleanup(target) = &mut data.terminator.unwind {
            *target = map[target.index()];
        }
    }
    body.blocks = kept;
    body.fn_spans = std::mem::take(&mut body.fn_spans)
        .into_iter()
        .filter(|(b, _)| !removed[b.index()])
        .map(|(b, span)| (map[b.index()], span))
        .collect();
    let old = std::mem::take(&mut body.call_regions);
    for (b, regions) in old.iter() {
        if !removed[b.index()] {
            body.call_regions.insert(map[b.index()], regions.clone());
        }
    }
    let old = std::mem::take(&mut body.item_callees);
    for (b, callee) in old.iter() {
        if !removed[b.index()] {
            body.item_callees.insert(map[b.index()], callee.clone());
        }
    }
}

fn retarget(kind: &mut TerminatorKind, map: &[BasicBlock]) {
    let new = |b: &mut BasicBlock| *b = map[b.index()];
    match kind {
        TerminatorKind::Goto(target)
        | TerminatorKind::Assert { target, .. }
        | TerminatorKind::Drop { target, .. } => new(target),
        TerminatorKind::SwitchInt {
            targets, otherwise, ..
        } => {
            targets.iter_mut().for_each(|(_, b)| new(b));
            new(otherwise);
        }
        TerminatorKind::Call { target, .. } | TerminatorKind::CallIndirect { target, .. } => {
            target.iter_mut().for_each(new)
        }
        TerminatorKind::Return
        | TerminatorKind::UnwindResume
        | TerminatorKind::UnwindTerminate
        | TerminatorKind::Unreachable => {}
    }
}

/// The drops in `body`, of a constant or `const fn`, that may run code:
/// `Drop` impls cannot run at compile time (E0493). Each is reported at
/// the binding or expression whose value it drops, once per place it is
/// dropped, as rustc does.
pub fn check_const(body: &Body) -> Vec<Diagnostic> {
    body.live_drops
        .iter()
        .map(|&(range, ty)| {
            Diagnostic::new(
                range,
                format!("destructor of `{ty}` cannot be evaluated at compile-time"),
            )
        })
        .collect()
}
