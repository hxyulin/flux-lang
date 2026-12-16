//! Which variants each enum place may hold, and the tests and drops this
//! decides.
//!
//! A `match` that takes a value out of an enum leaves the enum behind, and the
//! end of its scope drops it:
//!
//! ```text
//! loop {
//!     match match reader.peek() { Ok(byte) => byte, Err(error) => return Err(error) } {
//!         Some(b' ' | b'\n') => reader.advance(),
//!         other => return Ok(other),
//!     }
//! }
//! ```
//!
//! Here only `Ok` gets past the inner `match`, so no error is left to drop on
//! either way out of the outer one. rustc's drop elaboration counts the fields
//! of the variants a test ruled out as uninitialized. The analysis here does
//! the same after instantiation: it follows the possible variants of each enum
//! through the whole body, over joins, loops and unwind edges.

use rustc_hash::FxHashMap;

use flux_hir::ItemTree;
use flux_intern::sym;
use flux_ty::{Mutability, Signatures, Ty, TyKind};

use crate::{
    AggregateKind, BasicBlock, BasicBlockData, Body, Local, Operand, Place, ProjectionElem, Rvalue,
    Statement, StatementKind, TerminatorKind,
};

/// The most variants of an enum whose places are followed: a bit for each.
const MAX_VARIANTS: usize = 64;

/// An enum place, and the bits of all its variants.
struct Tracked {
    place: Place,
    all: u64,
}

/// The possible variants of the tracked places that may hold a value, by index,
/// sorted. A place that is not here was never written or was moved away, so
/// nothing reads or drops it from here, and it adds nothing where ways join:
/// a drop there runs only on the ways that wrote it.
type State = Vec<(u32, u64)>;

struct Analysis<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    body: &'a Body,
    tracked: Vec<Tracked>,
    indices: FxHashMap<Place, u32>,
    /// The tracked places of each local.
    locals: FxHashMap<Local, Vec<u32>>,
}

/// Removes the drops in `body`, whose types are known, of enums that hold a
/// variant without drop glue, and the tests of variants with one outcome.
pub(crate) fn simplify(items: &ItemTree, sigs: &Signatures, body: &mut Body) {
    let Some(analysis) = Analysis::new(items, sigs, body) else {
        return;
    };
    let entry = analysis.run();
    let (edits, emptied) = analysis.edits(&entry);
    if edits.is_empty() {
        return;
    }
    let mut jumps = Vec::new();
    for (block, kind) in edits {
        let data = &mut body.blocks[block];
        if let TerminatorKind::Goto(_) = kind {
            data.terminator.unwind = crate::UnwindAction::Unreachable;
            jumps.push(block);
        }
        data.terminator.kind = kind;
    }
    for block in emptied {
        body.blocks[block].statements.pop();
    }
    body.discard_unreachable();
    crate::drops::merge_dead(body, &jumps);
}

/// The enum place whose variant `data` ends by testing.
fn tested(data: &BasicBlockData) -> Option<&Place> {
    let TerminatorKind::SwitchInt {
        discr: Operand::Copy(tag) | Operand::Move(tag),
        variants: Some(_),
        ..
    } = &data.terminator.kind
    else {
        return None;
    };
    match data.statements.last() {
        Some(Statement {
            kind:
                StatementKind::Assign(
                    dest,
                    Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place),
                ),
            ..
        }) if dest == tag && dest.local != place.local => Some(place),
        _ => None,
    }
}

/// Whether a write to `a` may change what `b` holds: one contains the other.
/// Different variants of an enum share their memory.
fn overlap(a: &Place, b: &Place) -> bool {
    if a.local != b.local {
        return false;
    }
    let parts = a.projection.iter().zip(b.projection.iter());
    for pair in parts {
        match pair {
            (a, b) if a == b => {}
            (ProjectionElem::Field(_), ProjectionElem::Field(_)) => return false,
            _ => return true,
        }
    }
    true
}

fn get(state: &State, index: u32) -> Option<u64> {
    let at = state.binary_search_by_key(&index, |&(index, _)| index);
    at.ok().map(|at| state[at].1)
}

fn set(state: &mut State, index: u32, variants: u64) {
    match state.binary_search_by_key(&index, |&(index, _)| index) {
        Ok(at) => state[at].1 = variants,
        Err(at) => state.insert(at, (index, variants)),
    }
}

impl<'a> Analysis<'a> {
    fn new(items: &'a ItemTree, sigs: &'a Signatures, body: &'a Body) -> Option<Self> {
        let mut analysis = Analysis {
            items,
            sigs,
            body,
            tracked: Vec::new(),
            indices: FxHashMap::default(),
            locals: FxHashMap::default(),
        };
        // Anything may be written through these addresses, at any time.
        let mut exposed: FxHashMap<Local, Vec<&Place>> = FxHashMap::default();
        for data in body.blocks.values() {
            for statement in &data.statements {
                if let StatementKind::Assign(
                    _,
                    Rvalue::Ref {
                        raw,
                        mutability,
                        place,
                        ..
                    },
                ) = &statement.kind
                    && (*raw || *mutability == Mutability::Mut)
                    && !place.has_deref()
                {
                    exposed.entry(place.local).or_default().push(place);
                }
            }
        }
        for data in body.blocks.values() {
            if let Some(place) = tested(data) {
                analysis.track(place, &exposed);
            }
            if let TerminatorKind::Drop { place, .. } = &data.terminator.kind {
                analysis.track(place, &exposed);
            }
        }
        (!analysis.tracked.is_empty()).then_some(analysis)
    }

    fn track(&mut self, place: &Place, exposed: &FxHashMap<Local, Vec<&Place>>) {
        if self.indices.contains_key(place) || !self.is_inline(place) {
            return;
        }
        let ty = self.body.place_ty(place, self.sigs);
        let Some(variants) = self.variants(ty) else {
            return;
        };
        // An address inside of a variant cannot be used to change the variant.
        let written = exposed.get(&place.local).is_some_and(|borrows| {
            borrows.iter().any(|borrow| {
                borrow.projection.len() <= place.projection.len() && overlap(borrow, place)
            })
        });
        if written || !(1..=MAX_VARIANTS).contains(&variants) {
            return;
        }
        let index = self.tracked.len() as u32;
        self.indices.insert(place.clone(), index);
        self.locals.entry(place.local).or_default().push(index);
        self.tracked.push(Tracked {
            place: place.clone(),
            all: u64::MAX >> (MAX_VARIANTS - variants),
        });
    }

    fn variants(&self, ty: Ty) -> Option<usize> {
        match ty.kind() {
            TyKind::Adt(adt, _) => {
                let starts = self.sigs.variant_starts.get(adt.strukt)?;
                Some(starts.len() - 1)
            }
            _ => None,
        }
    }

    /// Whether only writes to its local, or through an exclusive borrow, change
    /// `place`: it is not behind a pointer, in a cell, or in a union, whose
    /// other fields share its memory.
    fn is_inline(&self, place: &Place) -> bool {
        let mut parts = place.projection.iter().enumerate();
        parts.all(|(len, part)| match part {
            ProjectionElem::Downcast(_) => true,
            ProjectionElem::Field(_) => {
                let owner = Place {
                    local: place.local,
                    projection: place.projection.prefix(len),
                };
                match self.body.place_ty(&owner, self.sigs).kind() {
                    TyKind::Tuple(_) => true,
                    TyKind::Adt(adt, _) => {
                        !self.items.structs[adt.strukt].is_union
                            && ![sym::cell, sym::ref_cell, sym::unsafe_cell]
                                .into_iter()
                                .any(|lang| flux_solve::is_lang(self.items, adt.strukt, lang))
                    }
                    _ => false,
                }
            }
            _ => false,
        })
    }

    /// What a write of an unknown value to `place` makes of the state.
    fn forget(&self, state: &mut State, place: &Place) {
        for &index in self.locals.get(&place.local).into_iter().flatten() {
            let tracked = &self.tracked[index as usize];
            if overlap(&tracked.place, place) {
                set(state, index, tracked.all);
            }
        }
    }

    /// Moves or drops `place`. The callee may use its memory.
    fn give_away(&self, state: &mut State, place: &Place) {
        if !self.locals.contains_key(&place.local) {
            return;
        }
        self.forget(state, place);
        self.move_out(state, place);
    }

    /// Nothing uses a value after its move, unless it is `Copy`.
    fn move_out(&self, state: &mut State, place: &Place) {
        if !self.locals.contains_key(&place.local) {
            return;
        }
        let ty = self.body.place_ty(place, self.sigs);
        if flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty) {
            state.retain(|&(index, _)| {
                let tracked = &self.tracked[index as usize].place;
                tracked.local != place.local || !tracked.projection.starts_with(&place.projection)
            });
        }
    }

    /// The variants that the places in `dest` hold once `value` is assigned to
    /// it, as far as `value` says.
    fn known(&self, state: &State, dest: &Place, value: &Rvalue) -> State {
        let mut known = State::new();
        match value {
            Rvalue::Aggregate(AggregateKind::Variant(_, variant), _) => {
                if let Some(&index) = self.indices.get(dest)
                    && (*variant as usize) < MAX_VARIANTS
                {
                    known.push((index, 1 << variant));
                }
            }
            Rvalue::Use(Operand::Copy(source) | Operand::Move(source))
                if self.locals.contains_key(&source.local) =>
            {
                for &index in self.locals.get(&dest.local).into_iter().flatten() {
                    let place = &self.tracked[index as usize].place;
                    let Some(rest) = place.projection.strip_prefix(&*dest.projection) else {
                        continue;
                    };
                    let parts = source.projection.iter().chain(rest);
                    let from = Place {
                        local: source.local,
                        projection: parts.copied().collect(),
                    };
                    if let Some(&from) = self.indices.get(&from)
                        && let Some(variants) = get(state, from)
                    {
                        known.push((index, variants));
                    }
                }
            }
            _ => {}
        }
        known
    }

    fn statement(&self, state: &mut State, statement: &StatementKind) {
        match statement {
            StatementKind::Assign(dest, value) => {
                let known = self.known(state, dest, value);
                for operand in value.operands() {
                    if let Operand::Move(place) = operand {
                        self.move_out(state, place);
                    }
                }
                // What is behind a pointer is in no place tracked here.
                let behind =
                    |part| matches!(part, &ProjectionElem::Deref | &ProjectionElem::BoxDeref);
                if self.locals.contains_key(&dest.local) && !dest.projection.iter().any(behind) {
                    self.forget(state, dest);
                    for (index, variants) in known {
                        set(state, index, variants);
                    }
                }
            }
            StatementKind::StorageDead(local) => {
                if self.locals.contains_key(local) {
                    state.retain(|&(index, _)| self.tracked[index as usize].place.local != *local);
                }
            }
            StatementKind::PlaceMention(_) => {}
        }
    }

    /// The state before the terminator of `data`.
    fn statements(&self, entry: &State, data: &BasicBlockData) -> State {
        let mut state = entry.clone();
        for statement in &data.statements {
            self.statement(&mut state, &statement.kind);
        }
        state
    }

    /// The tracked place `data` ends by testing, and the variants it may hold.
    fn test(&self, state: &State, data: &BasicBlockData) -> Option<(u32, u64)> {
        let &index = self.indices.get(tested(data)?)?;
        let all = self.tracked[index as usize].all;
        Some((index, get(state, index).unwrap_or(all)))
    }

    /// The state at the start of each block, or `None` if nothing gets there.
    fn run(&self) -> Vec<Option<State>> {
        let order = crate::lint::reverse_postorder(self.body);
        let mut entry: Vec<Option<State>> = vec![None; self.body.blocks.len()];
        let mut changed = vec![false; self.body.blocks.len()];
        let tracked = self.tracked.iter().enumerate();
        let start = tracked
            .filter(|(_, tracked)| self.body.is_param(tracked.place.local))
            .map(|(index, tracked)| (index as u32, tracked.all));
        entry[Body::entry().index()] = Some(start.collect());
        changed[Body::entry().index()] = true;
        // Each change adds a variant to a place, so this ends.
        let mut again = true;
        while std::mem::take(&mut again) {
            for &block in &order {
                if !std::mem::take(&mut changed[block.index()]) {
                    continue;
                }
                let data = &self.body.blocks[block];
                let at = entry[block.index()]
                    .as_ref()
                    .expect("a changed block is reached");
                let mut state = self.statements(at, data);
                let mut flow = |to: BasicBlock, state: &State| {
                    let joined = match &mut entry[to.index()] {
                        Some(old) => {
                            let mut more = false;
                            for &(index, variants) in state {
                                let before = get(old, index).unwrap_or(0);
                                if before | variants != before {
                                    set(old, index, before | variants);
                                    more = true;
                                }
                            }
                            more
                        }
                        new => {
                            *new = Some(state.clone());
                            true
                        }
                    };
                    if joined {
                        changed[to.index()] = true;
                        again = true;
                    }
                };
                if let Some((index, possible)) = self.test(&state, data) {
                    let mut rest = possible;
                    for (variants, to) in edges(&data.terminator.kind, &mut rest) {
                        if variants & possible != 0 {
                            set(&mut state, index, variants & possible);
                            flow(to, &state);
                        }
                    }
                    continue;
                }
                match &data.terminator.kind {
                    TerminatorKind::Call { args, dest, .. }
                    | TerminatorKind::CallIndirect { args, dest, .. } => {
                        for arg in args {
                            if let Operand::Move(place) = arg {
                                self.give_away(&mut state, place);
                            }
                        }
                        // A call that unwinds leaves a place without a value
                        // as it was.
                        if let crate::UnwindAction::Cleanup(cleanup) = data.terminator.unwind {
                            let mut unwound = state.clone();
                            for (index, variants) in &mut unwound {
                                let tracked = &self.tracked[*index as usize];
                                if overlap(&tracked.place, dest) {
                                    *variants = tracked.all;
                                }
                            }
                            flow(cleanup, &unwound);
                        }
                        self.forget(&mut state, dest);
                        for to in data.terminator.kind.successors() {
                            flow(to, &state);
                        }
                        continue;
                    }
                    TerminatorKind::Drop { place, .. } => self.give_away(&mut state, place),
                    _ => {}
                }
                for to in data.terminator.successors() {
                    flow(to, &state);
                }
            }
        }
        entry
    }

    /// The new terminators, and the blocks whose last statement reads a
    /// discriminant that no test needs.
    fn edits(
        &self,
        entry: &[Option<State>],
    ) -> (Vec<(BasicBlock, TerminatorKind)>, Vec<BasicBlock>) {
        let mut edits = Vec::new();
        let mut decided = Vec::new();
        for (block, data) in self.body.blocks.iter() {
            let Some(entry) = &entry[block.index()] else {
                continue;
            };
            match &data.terminator.kind {
                TerminatorKind::Drop { place, target } => {
                    let state = self.statements(entry, data);
                    let ty = self.body.place_ty(place, self.sigs);
                    match self.remaining(&state, place.clone(), ty, 4) {
                        Remaining::Nothing => edits.push((block, TerminatorKind::Goto(*target))),
                        Remaining::Place(part) if part != *place => edits.push((
                            block,
                            TerminatorKind::Drop {
                                place: part,
                                target: *target,
                            },
                        )),
                        Remaining::Place(_) => {}
                    }
                }
                kind @ TerminatorKind::SwitchInt {
                    discr, variants, ..
                } => {
                    let state = self.statements(entry, data);
                    let Some((_, possible)) = self.test(&state, data) else {
                        continue;
                    };
                    let mut rest = possible;
                    let left: Vec<_> = edges(kind, &mut rest)
                        .into_iter()
                        .filter(|&(variants, _)| variants & possible != 0)
                        .collect();
                    let Some(&(_, last)) = left.last() else {
                        continue;
                    };
                    if left.iter().all(|&(_, to)| to == last) {
                        edits.push((block, TerminatorKind::Goto(last)));
                        decided.push(block);
                    } else if left.len() < kind.successors().count() {
                        // The last way left needs no test.
                        let targets = left[..left.len() - 1]
                            .iter()
                            .map(|&(variants, to)| (u128::from(variants.trailing_zeros()), to))
                            .collect();
                        edits.push((
                            block,
                            TerminatorKind::SwitchInt {
                                discr: discr.clone(),
                                targets,
                                otherwise: last,
                                variants: *variants,
                            },
                        ));
                    }
                }
                _ => {}
            }
        }
        if !decided.is_empty() {
            let reads = crate::switches::local_reads(self.body);
            decided.retain(|&block| match &self.body.blocks[block].statements.last() {
                Some(Statement {
                    kind: StatementKind::Assign(tag, _),
                    ..
                }) => tag.projection.is_empty() && reads[tag.local.index()] == 1,
                _ => false,
            });
        }
        (edits, decided)
    }

    /// What a drop of `place`, of type `ty`, has to drop.
    fn remaining(&self, state: &State, place: Place, ty: Ty, depth: usize) -> Remaining {
        if !flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty) {
            return Remaining::Nothing;
        }
        let parts: Vec<(Place, &[Ty])> = match ty.kind() {
            _ if depth == 0 => return Remaining::Place(place),
            TyKind::Tuple(fields) => vec![(place.clone(), fields)],
            TyKind::Adt(adt, _) => {
                let drops_itself =
                    flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt).is_some();
                let Some(possible) = self
                    .indices
                    .get(&place)
                    .and_then(|&index| {
                        let all = self.tracked[index as usize].all;
                        get(state, index).filter(|&variants| variants != all)
                    })
                    .filter(|_| !drops_itself)
                else {
                    return Remaining::Place(place);
                };
                let mut parts = Vec::new();
                for variant in (0..MAX_VARIANTS as u32).filter(|v| possible >> v & 1 != 0) {
                    let Some(fields) = flux_solve::variant_fields(self.sigs, ty, variant) else {
                        return Remaining::Place(place);
                    };
                    parts.push((place.downcast(variant), fields));
                }
                parts
            }
            _ => return Remaining::Place(place),
        };
        let one = parts.len() == 1;
        let mut found = Remaining::Nothing;
        for (part, fields) in parts {
            for (index, &field) in fields.iter().enumerate() {
                let field = self.remaining(state, part.field(index as u32), field, depth - 1);
                if let Remaining::Place(_) = field {
                    if !one || matches!(found, Remaining::Place(_)) {
                        return Remaining::Place(place);
                    }
                    found = field;
                }
            }
        }
        found
    }
}

enum Remaining {
    Nothing,
    Place(Place),
}

/// Each way out of a test of variants, with the bits of the variants that take
/// it. `rest` is the possible variants, and what is left of them is in the last.
fn edges(kind: &TerminatorKind, rest: &mut u64) -> Vec<(u64, BasicBlock)> {
    let TerminatorKind::SwitchInt {
        targets, otherwise, ..
    } = kind
    else {
        unreachable!("tests are switches")
    };
    let mut edges = Vec::with_capacity(targets.len() + 1);
    for &(variant, to) in targets {
        let bit = if variant < MAX_VARIANTS as u128 {
            1 << variant
        } else {
            0
        };
        edges.push((bit, to));
        *rest &= !bit;
    }
    edges.push((*rest, *otherwise));
    edges
}
