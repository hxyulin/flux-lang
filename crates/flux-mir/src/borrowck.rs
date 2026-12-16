//! Borrow checking: a borrow must not conflict with other uses of what it
//! borrows while the reference may still be used.
//!
//! Each `&place` or `&mut place` is a *loan*, whose region `regions`
//! infers as rustc's non-lexical lifetimes do: the points where a
//! reference made from it, or a value holding one, may still be used,
//! and those its signature's lifetimes require (a reference returned,
//! or stored where a parameter points). A loan is *in scope* at the
//! points its region contains that are reachable from where it was made
//! without passing a write of what it borrows.
//!
//! While a loan is in scope, its place may not be moved out of (E0505)
//! or assigned (E0506); a mutable loan also forbids reading it (E0503)
//! and borrowing it again (E0499, E0502), and a shared one forbids
//! borrowing it mutably (E0502). Places conflict when one contains the
//! other: `s.a` and `s.b` do not. A *two-phase* loan, a method
//! receiver's auto-borrow, acts as a shared loan until the call
//! activates it. A binding whose scope ends while borrowed does not live
//! long enough (E0597), nor does a temporary (E0716) or a parameter; one
//! whose loan the function returns is E0515.
//!
//! This pass also checks what may be written or borrowed mutably: a
//! binding declared without `mut` (E0596, E0594, the latter for fields;
//! assignments to whole locals are [`init`](crate::init)'s) and anything
//! behind a shared reference or `*const` pointer, and that nothing is
//! moved out from behind a pointer (E0507).

mod regions;

use flux_hir::{Diagnostic, FunctionId, ImplId, ItemTree};
use flux_syntax::TextRange;
use flux_ty::{Mutability, Signatures, Ty, TyKind};

use crate::bitset::BitSet;
use crate::{
    BasicBlock, Body, Local, LocalKind, Operand, Place, ProjectionElem, Rvalue, StatementKind,
    TerminatorKind, place_name,
};

pub(crate) use regions::check_adt_declarations;
pub(crate) use regions::check_signature_projection_requirements;
pub use regions::{ClosureRequirements, Ext, Requirements};

/// The diagnostics for `body`'s conflicting borrows and its writes and
/// moves through pointers, given the requirements of the closures it
/// makes; and if it is a closure's, its requirements.
pub fn check(
    body: &Body,
    items: &ItemTree,
    sigs: &Signatures,
    requirements: &Requirements,
) -> (Vec<Diagnostic>, ClosureRequirements) {
    check_with_enclosing(body, items, sigs, requirements, None)
}

pub(crate) fn check_with_enclosing(
    body: &Body,
    items: &ItemTree,
    sigs: &Signatures,
    requirements: &Requirements,
    enclosing_function: Option<flux_hir::FunctionId>,
) -> (Vec<Diagnostic>, ClosureRequirements) {
    let loans = collect_loans(body);
    let infos: Vec<regions::LoanInfo<'_>> = loans
        .iter()
        .map(|(loan, _)| regions::LoanInfo {
            place: &loan.place,
            block: loan.block,
            statement: loan.statement,
        })
        .collect();
    let mut regions = regions::infer(body, items, sigs, &infos, requirements, enclosing_function);
    // The loans of each local's places, and those made into each local.
    let borrowed = regions::Adjacency::new(
        body.locals.len(),
        loans
            .iter()
            .enumerate()
            // A raw pointer does not loan its pointee's allocation. Retain
            // its region constraints, but no alias exclusion on that place.
            .filter(|(_, (loan, _))| raw_deref_index(body, sigs, &loan.place).is_none())
            .map(|(id, (loan, _))| (loan.place.local.index() as u32, id as u32)),
    );
    let made_into = regions::Adjacency::new(
        body.locals.len(),
        loans
            .iter()
            .enumerate()
            .map(|(id, (_, holder))| (holder.index() as u32, id as u32)),
    );
    let holders: Vec<Local> = loans.iter().map(|(_, holder)| *holder).collect();
    let mut checker = Checker {
        body,
        items,
        sigs,
        loans: &loans,
        regions: &regions,
        borrowed: &borrowed,
        made_into: &made_into,
        holders: &holders,
        diagnostics: Vec::new(),
        reported_dead: vec![false; loans.len()],
        in_aggregate: false,
        unique_access: false,
    };
    checker.destructors();
    for (block, data) in body.blocks.iter() {
        for (i, statement) in data.statements.iter().enumerate() {
            let point = regions.points.point(block, i);
            checker.statement(&statement.kind, statement.range, point);
        }
        let point = regions.points.point(block, data.statements.len());
        checker.terminator(&data.terminator.kind, data.terminator.range, point);
    }
    let mut diagnostics = checker.diagnostics;
    // A two-phase borrow conflicting with an earlier one, now active, is
    // reported where it is made; its activation repeats it.
    let mut seen = Vec::new();
    diagnostics.retain(|d| {
        if !d.message.starts_with("cannot borrow") {
            return true;
        }
        let key = (d.range.start(), d.message.clone());
        let new = !seen.contains(&key);
        seen.push(key);
        new
    });
    // Region errors where no other error is; several lifetimes may fail
    // at one place (`x == y` of an invariant type), each reported.
    let others = diagnostics.len();
    for d in std::mem::take(&mut regions.errors) {
        if !diagnostics[..others].iter().any(|e| e.range == d.range) {
            diagnostics.push(d);
        }
    }
    (diagnostics, std::mem::take(&mut regions.requirements))
}

/// The methods of the program's trait `impl` blocks whose lifetimes ask
/// more than their traits' methods do, which calls through the trait
/// could not know: rustc's "`impl` item signature doesn't match `trait`
/// item signature".
pub fn check_impl_methods(items: &ItemTree, sigs: &Signatures) -> Vec<Diagnostic> {
    impl_methods(items, items.core.impls)
        .iter()
        .filter_map(|method| method.check(items, sigs))
        .collect()
}

/// A method of a trait `impl` with the trait's method.
pub(crate) struct ImplMethod {
    imp: ImplId,
    method: FunctionId,
    trait_fn: FunctionId,
}

impl ImplMethod {
    pub(crate) fn check(&self, items: &ItemTree, sigs: &Signatures) -> Option<Diagnostic> {
        if regions::impl_method_matches(items, sigs, self.imp, self.method, self.trait_fn) {
            return None;
        }
        let function = &items.functions[self.method];
        let mut d = Diagnostic::new(
            function.def_range,
            "`impl` item signature doesn't match `trait` item signature",
        );
        d.file = function.loc.file;
        Some(d)
    }
}

/// The methods that [`check_impl_methods`] checks, from the `first` `impl` on.
pub(crate) fn impl_methods(items: &ItemTree, first: u32) -> Vec<ImplMethod> {
    let mut methods = Vec::new();
    for (imp, data) in items.impls.iter().skip(first as usize) {
        let Some(t) = data.trait_ else { continue };
        for &method in &data.functions {
            let function = &items.functions[method];
            if function.derived.is_none()
                && let Some(trait_fn) = items.traits[t].function(items, function.name)
            {
                methods.push(ImplMethod {
                    imp,
                    method,
                    trait_fn,
                });
            }
        }
    }
    methods
}

/// Supertraits must hold for every lifetime allowed by the impl header,
/// including when the impl has no methods and nothing uses it.
pub fn check_impl_supertraits(items: &ItemTree, sigs: &Signatures) -> Vec<Diagnostic> {
    check_impl_supertraits_from(items, sigs, items.core.impls)
}

pub(crate) fn check_impl_supertraits_from(
    items: &ItemTree,
    sigs: &Signatures,
    first: u32,
) -> Vec<Diagnostic> {
    items
        .impls
        .iter()
        .skip(first as usize)
        .filter_map(|(imp, data)| {
            data.trait_?;
            if !regions::impl_projection_bounds_well_formed(items, sigs, imp) {
                let mut d = Diagnostic::new(
                    data.self_range,
                    "associated output does not fulfill the required lifetime in the impl header",
                );
                d.file = data.file;
                return Some(d);
            }
            let message = match regions::impl_supertraits_match(items, sigs, imp) {
                Some(true) => return None,
                Some(false) => "supertrait lifetime requirements are not satisfied by the impl header",
                None => "supertrait lifetime requirements that cannot be resolved from the impl header are not supported yet",
            };
            let mut d = Diagnostic::new(data.self_range, message);
            d.file = data.file;
            Some(d)
        })
        .collect()
}

/// Check associated-value bound predicates and equalities at the declaration.
pub fn check_impl_associated_bounds(items: &ItemTree, sigs: &Signatures) -> Vec<Diagnostic> {
    check_impl_associated_bounds_from(items, sigs, items.core.impls)
}

pub(crate) fn check_impl_associated_bounds_from(
    items: &ItemTree,
    sigs: &Signatures,
    first: u32,
) -> Vec<Diagnostic> {
    items.impls.iter().skip(first as usize).filter_map(|(imp, data)| {
        data.trait_?;
        let message = match regions::impl_associated_bounds_match(items, sigs, imp) {
            Some(true) => return None,
            Some(false) => "associated type bound lifetime requirements are not satisfied by the impl header",
            None => "associated type bound requirements that cannot be resolved from the impl header are not supported yet",
        };
        let mut d = Diagnostic::new(data.self_range, message);
        d.file = data.file;
        Some(d)
    }).collect()
}

/// Associated value projections must select a valid impl even if unused.
pub fn check_impl_associated_values(items: &ItemTree, sigs: &Signatures) -> Vec<Diagnostic> {
    check_impl_associated_values_from(items, sigs, items.core.impls)
}

pub(crate) fn check_impl_associated_values_from(
    items: &ItemTree,
    sigs: &Signatures,
    first: u32,
) -> Vec<Diagnostic> {
    items.impls.iter().skip(first as usize).filter_map(|(imp, data)| {
        data.trait_?;
        let message = match regions::impl_associated_values_match(items, sigs, imp) {
            Some(true) => return None,
            Some(false) => "associated type projection lifetime requirements are not satisfied by the impl header",
            None => "associated type projection requirements that cannot be resolved from the impl header are not supported yet",
        };
        let mut d = Diagnostic::new(data.self_range, message);
        d.file = data.file;
        Some(d)
    }).collect()
}

struct Loan {
    place: Place,
    mutability: Mutability,
    two_phase: bool,
    /// A closure's mutable capture of a place behind a `&mut` in a
    /// binding that is not `mut` (`|| *r += 1`): rustc's unique
    /// borrow, whose conflicts it names as such (E0500, E0501, E0524).
    unique: bool,
    /// Where it was made.
    block: BasicBlock,
    statement: usize,
    range: TextRange,
}

fn collect_loans(body: &Body) -> Vec<(Loan, Local)> {
    let mut loans = Vec::new();
    for (block, data) in body.blocks.iter() {
        for (i, statement) in data.statements.iter().enumerate() {
            if let StatementKind::Assign(
                dest,
                Rvalue::Ref {
                    raw: false,
                    mutability,
                    place,
                    two_phase,
                },
            ) = &statement.kind
            {
                // A closure's capture outlives what it captures where it
                // uses it, as rustc reports.
                let capture = body.capture_uses.iter().find(|c| c.local == dest.local);
                let unique =
                    capture.is_some_and(|c| c.unique || is_unique(body, place, *mutability));
                let loan = Loan {
                    place: place.clone(),
                    mutability: *mutability,
                    two_phase: *two_phase,
                    unique,
                    block,
                    statement: i,
                    range: capture.map_or(statement.range, |c| c.range),
                };
                loans.push((loan, dest.local));
            }
        }
    }
    loans
}

/// Whether a closure's capture of `place` by a borrow of `mutability`
/// is rustc's unique borrow: mutable, through a dereference, of a
/// binding that is not `mut`.
fn is_unique(body: &Body, place: &Place, mutability: Mutability) -> bool {
    mutability == Mutability::Mut
        && place.has_deref()
        && matches!(
            body.locals[place.local].kind,
            LocalKind::User { mutable: false, .. }
        )
}

/// The locals a statement reads, as values or as pointers to go through.
fn place_uses(place: &Place, set: &mut dyn FnMut(Local, bool)) {
    if place.has_deref() {
        set(place.local, true);
    }
}

fn operand_uses(operand: &Operand, set: &mut dyn FnMut(Local, bool)) {
    if let Operand::Copy(place) | Operand::Move(place) = operand {
        set(place.local, true);
    }
}

/// Updates the live locals from after the statement to before it,
/// through `set`.
fn statement_transfer(kind: &StatementKind, set: &mut dyn FnMut(Local, bool)) {
    match kind {
        StatementKind::Assign(dest, rvalue) => {
            if dest.projection.is_empty() {
                set(dest.local, false);
            }
            place_uses(dest, set);
            match rvalue {
                // Borrowing a value that holds loans uses them, and so
                // does reading the length of a slice behind one.
                Rvalue::Ref { place, .. }
                | Rvalue::Len { place, .. }
                | Rvalue::Discriminant(place) => {
                    place_uses(place, set);
                    set(place.local, true);
                }
                // Drop reads the enum's storage, not references in
                // its fields. Only a pointer used to reach it must stay live.
                Rvalue::DiscriminantForDrop(place) => place_uses(place, set),
                _ => {
                    for operand in rvalue.operands() {
                        operand_uses(operand, set);
                    }
                }
            }
        }
        StatementKind::StorageDead(local) => set(*local, false),
        StatementKind::PlaceMention(place) => set(place.local, true),
    }
}

fn terminator_transfer_with_drops(
    kind: &TerminatorKind,
    set: &mut dyn FnMut(Local, bool),
    include_drops: bool,
) {
    if let TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } = kind
        && dest.projection.is_empty()
    {
        set(dest.local, false);
    }
    for operand in kind.operands() {
        operand_uses(operand, set);
    }
    match kind {
        TerminatorKind::Call { dest, .. } | TerminatorKind::CallIndirect { dest, .. } => {
            place_uses(dest, set)
        }
        // Dropping a value may use the references in it.
        TerminatorKind::Drop { place, .. } if include_drops => set(place.local, true),
        _ => {}
    }
}

/// The locals live at the end of each block, in order, of those
/// `tracked`: whether one is live depends on its own uses alone. Borrow
/// checking tracks lifetime-bearing types; coroutine layouts track all types.
/// A block's are few, so
/// they are listed rather than a bit each for every local.
pub(crate) fn liveness_where(
    body: &Body,
    tracked: &[bool],
    include_drops: bool,
    held: Option<&HeldLocals>,
) -> Vec<Vec<u32>> {
    let block_count = body.blocks.len();
    if block_count == 0 {
        return Vec::new();
    }
    let mut local_to_bit = vec![u32::MAX; body.locals.len()];
    let mut bit_to_local = Vec::new();
    for (local, &is_tracked) in tracked.iter().enumerate() {
        if is_tracked {
            local_to_bit[local] = bit_to_local.len() as u32;
            bit_to_local.push(local as u32);
        }
    }
    let bit_count = bit_to_local.len();
    if bit_count == 0 {
        return vec![Vec::new(); block_count];
    }
    let words = bit_count.div_ceil(64);
    let total_words = block_count.saturating_mul(words);
    // Dense `blocks × locals` bitsets are fast on small/medium CFGs but become
    // quadratic on huge straight-line bodies with thousands of short-lived
    // temporaries; fall back to sparse sorted lists above the budget.
    if total_words > 16_384 {
        return liveness_where_sparse(body, tracked, include_drops, held);
    }
    let mut gen_bits = vec![0u64; total_words];
    let mut kill_bits = vec![0u64; total_words];
    let mut held_start = held.map(|_| vec![0u64; total_words]);
    let mut held_end = held.map(|_| vec![0u64; total_words]);

    // Precompute per-block gen/kill and optional held masks once so the
    // fixpoint loop never re-walks statements.
    for (block, data) in body.blocks.iter() {
        let base = block.index() * words;
        let g = &mut gen_bits[base..base + words];
        let k = &mut kill_bits[base..base + words];
        let mut set = |local: Local, value: bool| {
            let bit = local_to_bit[local.index()];
            if bit == u32::MAX {
                return;
            }
            let w = (bit as usize) / 64;
            let mask = 1u64 << ((bit as usize) % 64);
            if value {
                g[w] |= mask;
                k[w] &= !mask;
            } else {
                g[w] &= !mask;
                k[w] |= mask;
            }
        };
        terminator_transfer_with_drops(&data.terminator.kind, &mut set, include_drops);
        for statement in data.statements.iter().rev() {
            statement_transfer(&statement.kind, &mut set);
        }
        if let Some(held) = held {
            let hs = &mut held_start.as_mut().unwrap()[base..base + words];
            let he = &mut held_end.as_mut().unwrap()[base..base + words];
            for (bit, &local) in bit_to_local.iter().enumerate() {
                let w = bit / 64;
                let mask = 1u64 << (bit % 64);
                if held.at_start(block, local) {
                    hs[w] |= mask;
                }
                if held.at_end(block, local) {
                    he[w] |= mask;
                }
            }
        }
    }

    // DFS postorder gives fast backward convergence on reducible CFGs.
    let mut order = Vec::with_capacity(block_count);
    let mut visited = vec![false; block_count];
    let mut stack: Vec<(usize, bool)> = vec![(Body::entry().index(), false)];
    while let Some((b, expanded)) = stack.pop() {
        if expanded {
            order.push(b);
            continue;
        }
        if std::mem::replace(&mut visited[b], true) {
            continue;
        }
        stack.push((b, true));
        for succ in body.blocks[BasicBlock::from_raw(b as u32)]
            .terminator
            .successors()
        {
            if !visited[succ.index()] {
                stack.push((succ.index(), false));
            }
        }
    }
    for b in (0..block_count).rev() {
        if !visited[b] {
            order.push(b);
        }
    }

    let mut live_in = vec![0u64; total_words];
    let mut live_out = vec![0u64; total_words];
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            let base = b * words;
            let data = &body.blocks[BasicBlock::from_raw(b as u32)];
            for w in 0..words {
                live_out[base + w] = 0;
            }
            for succ in data.terminator.successors() {
                let sbase = succ.index() * words;
                for w in 0..words {
                    live_out[base + w] |= live_in[sbase + w];
                }
            }
            if let Some(he) = &held_end {
                for w in 0..words {
                    live_out[base + w] &= he[base + w];
                }
            }
            let hs = held_start.as_deref();
            for w in 0..words {
                let mut new_in = (live_out[base + w] & !kill_bits[base + w]) | gen_bits[base + w];
                if let Some(hs) = hs {
                    new_in &= hs[base + w];
                }
                if new_in != live_in[base + w] {
                    live_in[base + w] = new_in;
                    changed = true;
                }
            }
        }
    }

    let mut result = vec![Vec::new(); block_count];
    for (b, out) in result.iter_mut().enumerate() {
        let base = b * words;
        for w in 0..words {
            let mut word = live_out[base + w];
            while word != 0 {
                let tz = word.trailing_zeros() as usize;
                out.push(bit_to_local[w * 64 + tz]);
                word &= word - 1;
            }
        }
    }
    result
}

fn liveness_where_sparse(
    body: &Body,
    tracked: &[bool],
    include_drops: bool,
    held: Option<&HeldLocals>,
) -> Vec<Vec<u32>> {
    let mut live_in = vec![Vec::new(); body.blocks.len()];
    let mut live_out = vec![Vec::new(); body.blocks.len()];
    let mut live = BitSet::new_empty(body.locals.len());
    let mut members: Vec<u32> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        for (block, data) in body.blocks.iter().rev() {
            members.clear();
            for successor in data.terminator.successors() {
                for &local in &live_in[successor.index()] {
                    if !live.set(local as usize, true) {
                        members.push(local);
                    }
                }
            }
            members.sort_unstable();
            if let Some(held) = held {
                members.retain(|&local| {
                    if held.at_end(block, local) {
                        true
                    } else {
                        live.remove(local as usize);
                        false
                    }
                });
            }
            live_out[block.index()].clone_from(&members);
            let mut set = |local: Local, value: bool| {
                if tracked[local.index()] && !live.set(local.index(), value) && value {
                    members.push(local.index() as u32);
                }
            };
            terminator_transfer_with_drops(&data.terminator.kind, &mut set, include_drops);
            for statement in data.statements.iter().rev() {
                statement_transfer(&statement.kind, &mut set);
            }
            members.retain(|&local| {
                live.set(local as usize, false)
                    && held.is_none_or(|held| held.at_start(block, local))
            });
            members.sort_unstable();
            if members != live_in[block.index()] {
                live_in[block.index()].clone_from(&members);
                changed = true;
            }
        }
    }
    live_out
}

/// Whether locals hold a value at the ends of each block.
pub(crate) struct HeldLocals {
    /// Each local's bit in the sets, if it is in them.
    bits: Vec<Option<u32>>,
    /// At each block's start, and where it ends.
    blocks: Vec<(BitSet, BitSet)>,
}

impl HeldLocals {
    /// A local not in the sets holds a value wherever it is live.
    fn at_start(&self, block: BasicBlock, local: u32) -> bool {
        self.bits[local as usize].is_none_or(|bit| self.blocks[block.index()].0[bit as usize])
    }

    pub(crate) fn at_end(&self, block: BasicBlock, local: u32) -> bool {
        self.bits[local as usize].is_none_or(|bit| self.blocks[block.index()].1[bit as usize])
    }
}

/// Shared drop ladders can test a drop flag for a value moved on one incoming
/// path. That conditional drop must not extend the value's borrow along that
/// path after the move. Keep liveness within the local's initialized storage.
/// Any other use finds a value, so only the locals dropped need this.
pub(crate) fn held_locals(body: &Body, sigs: &Signatures, tracked: &[bool]) -> HeldLocals {
    let mut dropped = vec![false; body.locals.len()];
    for data in body.blocks.values() {
        if let TerminatorKind::Drop { place, .. } = &data.terminator.kind {
            dropped[place.local.index()] = tracked[place.local.index()];
        }
    }
    held_locals_at(body, sigs, &dropped, true)
}

/// Initialized storage just before each terminator. In particular a suspended
/// call's output does not exist yet, even if live in its normal successor.
pub(crate) fn held_before_terminators(
    body: &Body,
    sigs: &Signatures,
    tracked: &[bool],
) -> HeldLocals {
    held_locals_at(body, sigs, tracked, false)
}

fn held_locals_at(
    body: &Body,
    sigs: &Signatures,
    tracked: &[bool],
    terminator_effects: bool,
) -> HeldLocals {
    use crate::init::{MovePaths, State, analyze, statement_events, terminator_events};
    let mut count = 0;
    let bits: Vec<Option<u32>> = tracked
        .iter()
        .map(|&tracked| {
            count += u32::from(tracked);
            tracked.then(|| count - 1)
        })
        .collect();
    let count = count as usize;
    if count == 0 {
        return HeldLocals {
            bits,
            blocks: Vec::new(),
        };
    }
    let paths = MovePaths::new(body, sigs, |local| tracked[local.index()]);
    let entries = analyze(body, &paths, true);
    let mut state = State::new(paths.paths.len());
    let held = |state: &State| {
        let mut locals = BitSet::new_empty(count);
        for (word_index, &word) in state.maybe_held.words.iter().enumerate() {
            let mut set = word;
            while set != 0 {
                let index = word_index * 64 + set.trailing_zeros() as usize;
                if let Some(bit) = bits[paths.paths[index].local.index()] {
                    locals.insert(bit as usize);
                }
                set &= set - 1;
            }
        }
        locals
    };
    let blocks = body
        .blocks
        .iter()
        .map(|(block, data)| {
            if !entries.load(block.index(), &mut state) {
                return (BitSet::new_empty(count), BitSet::new_empty(count));
            }
            let before = held(&state);
            for statement in &data.statements {
                for event in statement_events(&statement.kind) {
                    paths.apply(&mut state, &event, true);
                }
            }
            if terminator_effects {
                for event in terminator_events(&data.terminator.kind) {
                    paths.apply(&mut state, &event, true);
                }
            }
            (before, held(&state))
        })
        .collect();
    HeldLocals { bits, blocks }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Move,
    Write,
    Borrow(Mutability),
    /// A two-phase `&mut` before its call: it conflicts as a shared
    /// borrow does, but is reported as the mutable borrow it is.
    Reserve,
}

struct Checker<'a> {
    body: &'a Body,
    items: &'a ItemTree,
    sigs: &'a Signatures,
    loans: &'a [(Loan, Local)],
    regions: &'a regions::Regions,
    /// The loans of each local's places, in order: those an access to a
    /// place of it may conflict with.
    borrowed: &'a regions::Adjacency,
    /// The loans made into each local, in order.
    made_into: &'a regions::Adjacency,
    /// The local each loan is made into, which holds a two-phase one
    /// until its call.
    holders: &'a [Local],
    diagnostics: Vec<Diagnostic>,
    /// Loans already reported for outliving what they borrow.
    reported_dead: Vec<bool>,
    /// Checking the operands of an aggregate.
    in_aggregate: bool,
    /// The access being checked is a closure's unique capture.
    unique_access: bool,
}

/// The loans in scope at a point, except `except`.
#[derive(Clone, Copy)]
struct Live {
    point: u32,
    except: Option<usize>,
}

fn raw_deref_index(body: &Body, sigs: &Signatures, place: &Place) -> Option<usize> {
    place.projection.iter().enumerate().find_map(|(i, &elem)| {
        (elem == ProjectionElem::Deref
            && matches!(
                body.place_ty(
                    &Place {
                        local: place.local,
                        projection: place.projection.prefix(i),
                    },
                    sigs
                )
                .kind(),
                TyKind::RawPtr(..)
            ))
        .then_some(i)
    })
}

/// Whether one place contains the other: they are the same local and
/// one projection is a prefix of the other. Elements of an array at
/// indices in locals may be the same whatever their indices, as rustc
/// assumes; those at constant indices (a slice pattern's) are the same
/// only where the indices may be, as rustc decides.
fn overlaps(body: &Body, sigs: &Signatures, a: &Place, b: &Place) -> bool {
    if a.local != b.local {
        return false;
    }
    for (i, (&x, &y)) in a.projection.iter().zip(b.projection.iter()).enumerate() {
        if x == y {
            continue;
        }
        if matches!(x, ProjectionElem::Field(_)) {
            let prefix = Place {
                local: a.local,
                projection: a.projection.prefix(i),
            };
            if matches!(body.place_ty(&prefix, sigs).kind(), TyKind::Adt(adt, _) if sigs.unions.contains(&adt.strukt))
            {
                // Once different union fields are selected, all subsequent
                // projections may alias, even if their field numbers differ.
                return true;
            }
        }
        if !elements_may_overlap(x, y) {
            return false;
        }
    }
    true
}

fn elements_may_overlap(x: ProjectionElem, y: ProjectionElem) -> bool {
    use ProjectionElem::{ConstantIndex, Index, Subslice};
    match (x, y) {
        (Index(_), Index(_) | ConstantIndex { .. } | Subslice { .. })
        | (ConstantIndex { .. } | Subslice { .. }, Index(_))
        | (Subslice { .. }, Subslice { .. }) => true,
        (
            ConstantIndex {
                offset: a,
                min_length: m,
                from_end: e,
            },
            ConstantIndex {
                offset: b,
                min_length: n,
                from_end: f,
            },
        ) => {
            if e == f {
                a == b
            } else {
                // One from the start, one from the end, of at least
                // `min` elements.
                let (begin, end) = if e { (b, a) } else { (a, b) };
                begin >= m.max(n).saturating_sub(end)
            }
        }
        (c @ ConstantIndex { .. }, s @ Subslice { .. })
        | (s @ Subslice { .. }, c @ ConstantIndex { .. }) => {
            let (
                ConstantIndex {
                    offset,
                    min_length,
                    from_end,
                },
                Subslice {
                    from,
                    to,
                    from_end: slice_from_end,
                },
            ) = (c, s)
            else {
                unreachable!()
            };
            match (from_end, slice_from_end) {
                (false, false) => offset >= from && offset < to,
                (true, false) => {
                    let index = min_length.saturating_sub(offset);
                    index >= from && index < to
                }
                (false, true) => offset >= from,
                (true, true) => offset > to,
            }
        }
        _ => x == y,
    }
}

impl Checker<'_> {
    fn error(&mut self, range: TextRange, message: String) {
        // One error per place in the source: `x += 1` both reads and
        // writes `x`, and rustc reports only the first conflict.
        if self.diagnostics.iter().any(|d| d.range == range) {
            return;
        }
        self.diagnostics.push(Diagnostic::new(range, message));
    }

    fn name(&self, place: &Place) -> String {
        place_name(self.body, self.items, self.sigs, place)
    }

    /// If `place` is a static or part of one, not behind another
    /// pointer: the static's name, whether it is mutable, and whether
    /// `place` is all of it.
    fn static_of(&self, place: &Place) -> Option<(String, bool, bool)> {
        let LocalKind::Static(id) = self.body.locals[place.local].kind else {
            return None;
        };
        if place
            .projection
            .iter()
            .rposition(|&e| e == ProjectionElem::Deref)
            != Some(0)
        {
            return None;
        }
        let data = &self.items.consts[id];
        let name = data.name.map_or("_".to_owned(), |n| n.to_string());
        Some((name, data.is_static_mut(), place.projection.len() == 1))
    }

    /// Whether loan `id` is in scope at `live`'s point.
    fn is_live(&self, id: usize, live: &Live) -> bool {
        Some(id) != live.except && self.regions.loan_scopes[id].contains(live.point)
    }

    fn statement(&mut self, kind: &StatementKind, range: TextRange, point: u32) {
        let live = &Live {
            point,
            except: None,
        };
        match kind {
            StatementKind::Assign(dest, rvalue) => {
                match rvalue {
                    Rvalue::Ref {
                        mutability,
                        place,
                        two_phase,
                        ..
                    } => {
                        if *mutability == Mutability::Mut {
                            let capture = self
                                .body
                                .capture_uses
                                .iter()
                                .find(|c| c.local == dest.local);
                            match capture {
                                Some(capture) => {
                                    if !capture.unique {
                                        self.check_capture_borrow(
                                            place,
                                            capture.range,
                                            capture.assigned,
                                        );
                                    }
                                }
                                None => self.check_mutable_borrow(place, range),
                            }
                            self.unique_access = capture.is_some_and(|c| {
                                c.unique || is_unique(self.body, place, *mutability)
                            });
                        }
                        // A two-phase borrow is shared until the call.
                        let access = if *two_phase {
                            Access::Reserve
                        } else {
                            Access::Borrow(*mutability)
                        };
                        self.access(place, access, live, range);
                        self.unique_access = false;
                    }
                    // `len` borrows its receiver; a bounds check reads
                    // only the pointer a slice is behind.
                    Rvalue::Len {
                        place,
                        borrows: true,
                    } => self.access(place, Access::Borrow(Mutability::Not), live, range),
                    Rvalue::Len { .. } => {}
                    // A `match` reads the discriminant, which conflicts with
                    // a live mutable loan (E0503).
                    Rvalue::Discriminant(place) => {
                        self.access(place, Access::Read, live, range);
                    }
                    _ => {
                        self.in_aggregate =
                            matches!(rvalue, Rvalue::Aggregate(..) | Rvalue::InlineAsm { .. });
                        for operand in rvalue.operands() {
                            self.operand(operand, live, range);
                        }
                    }
                }
                self.write(dest, live, range);
            }
            StatementKind::PlaceMention(_) => {}
            StatementKind::StorageDead(local) => {
                let borrowed = self.borrowed;
                for &id in &borrowed[local.index()] {
                    let id = id as usize;
                    if self.is_live(id, live) && !self.loans[id].0.place.has_deref() {
                        self.dead(id, range);
                    }
                }
            }
        }
    }

    fn terminator(&mut self, kind: &TerminatorKind, range: TextRange, point: u32) {
        self.in_aggregate = false;
        let live = &Live {
            point,
            except: None,
        };
        for operand in kind.operands() {
            self.operand(operand, live, range);
        }
        // A temporary dropped while a reference to it is still to be
        // used (E0716); a binding's scope ending is E0597, at its
        // `StorageDead`.
        if let TerminatorKind::Drop { place, .. } = kind
            && self.body.locals[place.local].kind.is_temp()
            && !place.has_deref()
        {
            let borrowed = self.borrowed;
            let dead = borrowed[place.local.index()].iter().find(|&&id| {
                self.is_live(id as usize, live)
                    && self.drop_overlaps(place, &self.loans[id as usize].0.place)
            });
            if let Some(&id) = dead {
                self.dead(id as usize, range);
            }
        }
        // What the function returns may not borrow what dies with it:
        // its parameters and temporaries (bindings die before).
        // A constant's temporaries in its value live forever.
        if let TerminatorKind::Return = kind
            && self.body.owner.is_some()
        {
            for id in 0..self.loans.len() {
                let place = &self.loans[id].0.place;
                let local = self.body.locals[place.local].kind;
                if !place.has_deref()
                    && !matches!(local, LocalKind::Static(_) | LocalKind::Return)
                    && self.is_live(id, live)
                {
                    self.dead(id, range);
                }
            }
        }
        let (TerminatorKind::Call { args, dest, .. }
        | TerminatorKind::CallIndirect { args, dest, .. }) = kind
        else {
            return;
        };
        let passed = args.iter().filter_map(|arg| match arg {
            Operand::Copy(place) | Operand::Move(place) => Some(place.local),
            Operand::Const(_) => None,
        });
        // Activate the two-phase borrows of receivers.
        let made_into = self.made_into;
        for local in passed {
            for &id in &made_into[local.index()] {
                let loan = &self.loans[id as usize].0;
                if loan.two_phase {
                    let others = &Live {
                        point,
                        except: Some(id as usize),
                    };
                    let place = loan.place.clone();
                    self.access(&place, Access::Borrow(Mutability::Mut), others, range);
                }
            }
        }
        self.write(dest, live, range);
    }

    /// Whether dropping the value in `dropped` frees or runs code on what
    /// `borrowed` is: part of the value, or something a user destructor
    /// may reach.
    fn drop_overlaps(&self, dropped: &Place, borrowed: &Place) -> bool {
        overlaps(self.body, self.sigs, dropped, borrowed)
            && (!borrowed.projection[dropped.projection.len().min(borrowed.projection.len())..]
                .contains(&ProjectionElem::Deref)
                || self.destructor_reaches(dropped.projection.len(), borrowed))
    }

    /// Whether a user destructor run by dropping the value at the first
    /// `len` elements of `borrowed`'s path may reach `borrowed`. Drop glue
    /// follows owned fields, including `Box` contents, and only a destructor
    /// goes through the references in them.
    fn destructor_reaches(&self, len: usize, borrowed: &Place) -> bool {
        (len..borrowed.projection.len())
            .take_while(|&i| borrowed.projection[i] != ProjectionElem::Deref)
            .any(|i| self.in_destructor(i, borrowed))
    }

    /// Whether element `i` of `place` selects part of a value with a `Drop`
    /// impl. A `Box` gives up its contents before its own is run.
    fn in_destructor(&self, i: usize, place: &Place) -> bool {
        if matches!(
            place.projection[i],
            ProjectionElem::BoxDeref | ProjectionElem::Deref
        ) {
            return false;
        }
        let prefix = Place {
            local: place.local,
            projection: place.projection.prefix(i),
        };
        matches!(self.body.place_ty(&prefix, self.sigs).kind(), TyKind::Adt(adt, _)
            if flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt).is_some())
    }

    /// Whether `place` is behind a shared reference, whose borrows last
    /// whatever happens to the reference.
    fn behind_shared(&self, place: &Place) -> bool {
        (0..place.projection.len()).any(|i| {
            let prefix = Place {
                local: place.local,
                projection: place.projection.prefix(i),
            };
            place.projection[i] == ProjectionElem::Deref
                && matches!(
                    self.body.place_ty(&prefix, self.sigs).kind(),
                    TyKind::Ref(Mutability::Not, _)
                )
        })
    }

    /// Reports borrows in scope where a user destructor may use what they
    /// borrow: of a value overwritten (E0506), or one whose scope ends
    /// (E0713). Assignments come first, since each follows its own drop.
    fn destructors(&mut self) {
        let reached: Vec<Vec<usize>> = self
            .body
            .locals
            .iter()
            .map(|(local, _)| {
                let loans = self.borrowed[local.index()].iter().map(|&id| id as usize);
                loans
                    .filter(|&id| {
                        let place = &self.loans[id].0.place;
                        (0..place.projection.len()).any(|i| self.in_destructor(i, place))
                            && !self.behind_shared(place)
                    })
                    .collect()
            })
            .collect();
        if reached.iter().all(Vec::is_empty) {
            return;
        }
        let conflict = |this: &Self, place: &Place, point| {
            let live = Live {
                point,
                except: None,
            };
            reached[place.local.index()].iter().copied().find(|&id| {
                let borrowed = &this.loans[id].0.place;
                !this.reported_dead[id]
                    && this.is_live(id, &live)
                    && overlaps(this.body, this.sigs, place, borrowed)
                    && this.destructor_reaches(place.projection.len(), borrowed)
            })
        };
        for (block, data) in self.body.blocks.iter() {
            for (i, statement) in data.statements.iter().enumerate() {
                if let StatementKind::Assign(dest, _) = &statement.kind {
                    let point = self.regions.points.point(block, i);
                    while let Some(id) = conflict(self, dest, point) {
                        self.reported_dead[id] = true;
                        let message = format!(
                            "cannot assign to `{}` because it is borrowed",
                            self.name(dest)
                        );
                        self.error(statement.range, message);
                    }
                }
            }
        }
        for (block, data) in self.body.blocks.iter() {
            if let TerminatorKind::Drop { place, .. } = &data.terminator.kind {
                let point = self.regions.points.point(block, data.statements.len());
                while let Some(id) = conflict(self, place, point) {
                    self.reported_dead[id] = true;
                    self.error(
                        self.loans[id].0.range,
                        "borrow may still be in use when destructor runs".into(),
                    );
                }
            }
        }
    }

    /// Loan `id` is in scope where what it borrows dies, at `range`:
    /// E0515 if it does because the function returns it, otherwise
    /// E0597, or E0716 for a temporary.
    fn dead(&mut self, id: usize, range: TextRange) {
        if self.reported_dead[id] {
            return;
        }
        self.reported_dead[id] = true;
        let loan = &self.loans[id].0;
        let local = loan.place.local;
        let kind = self.body.locals[local].kind;
        let is_param = self.body.is_param(local);
        // A closure's borrow of what it captures, which must outlive the
        // function: rustc's E0373, at the closure.
        let escape = self.regions.escape(id);
        if escape.is_some_and(|(c, _)| c != regions::Category::ClosureBounds)
            && self.body.upvars.is_none()
            && let Some(closure) = self.capturing_closure(id)
        {
            let message = format!(
                "closure may outlive the current function, but it borrows `{}`, which is owned by the current function",
                self.name(&loan.place)
            );
            self.error(closure, message);
            return;
        }
        if let Some((regions::Category::Return, at)) = escape
            && self.body.owner.is_some()
        {
            let reference = if at == loan.range {
                "reference to"
            } else {
                "value referencing"
            };
            let what = match kind {
                LocalKind::User { .. } | LocalKind::Param if is_param => match kind {
                    LocalKind::User { .. } => {
                        format!("function parameter `{}`", self.name(&loan.place))
                    }
                    _ => "function parameter".to_owned(),
                },
                LocalKind::User { .. } if loan.place.projection.is_empty() => {
                    format!("local variable `{}`", self.name(&loan.place))
                }
                LocalKind::User { .. } => format!("local data `{}`", self.name(&loan.place)),
                _ => "temporary value".to_owned(),
            };
            let message = format!("cannot return {reference} {what}");
            self.error(at, message);
            return;
        }
        if kind.is_temp() {
            self.error(range, "temporary value dropped while borrowed".into());
            return;
        }
        let message = format!("`{}` does not live long enough", self.name(&loan.place));
        self.error(loan.range, message);
    }

    /// Where the closure is made whose capture loan `id` is, if it is one.
    fn capturing_closure(&self, id: usize) -> Option<TextRange> {
        let (loan, temp) = &self.loans[id];
        let body = self.body;
        body.capture_uses.iter().find(|c| c.local == *temp)?;
        body.blocks[loan.block]
            .statements
            .iter()
            .skip(loan.statement + 1)
            .find_map(|statement| match &statement.kind {
                StatementKind::Assign(_, Rvalue::Aggregate(crate::AggregateKind::Closure, ops))
                    if ops.iter().any(|op| match op {
                        Operand::Move(p) | Operand::Copy(p) => p.local == *temp,
                        Operand::Const(_) => false,
                    }) =>
                {
                    Some(statement.range)
                }
                _ => None,
            })
    }

    fn operand(&mut self, operand: &Operand, live: &Live, range: TextRange) {
        match operand {
            Operand::Copy(place) => self.access(place, Access::Read, live, range),
            Operand::Move(place) => {
                // An element at an index in a local, or a slice pattern's
                // element of a slice (an array's are places of their own).
                let hole = place
                    .projection
                    .iter()
                    .enumerate()
                    .rposition(|(i, e)| match e {
                        ProjectionElem::Index(_) => true,
                        ProjectionElem::ConstantIndex { .. } | ProjectionElem::Subslice { .. } => {
                            let base = Place {
                                local: place.local,
                                projection: place.projection.prefix(i),
                            };
                            self.body.place_ty(&base, self.sigs).is_unsized()
                        }
                        _ => false,
                    });
                if let Some(last) = hole {
                    // Moving out of an element would leave a hole (E0508).
                    let base = Place {
                        local: place.local,
                        projection: place.projection.prefix(last),
                    };
                    let ty = self.body.place_ty(&base, self.sigs);
                    let what = if ty.is_unsized() { "slice" } else { "array" };
                    let message = format!("cannot move out of type `{ty}`, a non-copy {what}");
                    self.error(range, message);
                } else if place.has_deref() {
                    self.check_move_out(place, range);
                } else if let Some(ty) = self.drop_owner(place) {
                    let message = format!(
                        "cannot move out of type `{ty}`, which implements the `Drop` trait"
                    );
                    // Once per field `..base` moves, but once per pattern.
                    if self.in_aggregate {
                        self.diagnostics.push(Diagnostic::new(range, message));
                    } else {
                        self.error(range, message);
                    }
                } else {
                    self.access(place, Access::Move, live, range);
                }
            }
            Operand::Const(_) => {}
        }
    }

    fn write(&mut self, place: &Place, live: &Live, range: TextRange) {
        if let Some((name, false, whole)) = self.static_of(place) {
            let message = if whole {
                format!("cannot assign to immutable static item `{name}`")
            } else {
                format!(
                    "cannot assign to `{}`, as `{name}` is an immutable static item",
                    self.name(place)
                )
            };
            return self.error(range, message);
        }
        if let Some(message) = self.captured_write(place, "assign to") {
            return self.error(range, message);
        }
        if let Some(what) = self.immutable_overload(place) {
            return self.error(range, format!("cannot assign to data in {what}"));
        }
        if let Some(pointer) = self.immutable_pointer(place)
            && !matches!(
                pointer.kind(),
                TyKind::Ref(Mutability::Mut, _) | TyKind::RawPtr(Mutability::Mut, _)
            )
        {
            let message = format!(
                "cannot assign to `{}`, which is behind {}",
                self.name(place),
                pointer_kind(pointer)
            );
            return self.error(range, message);
        }
        self.access(place, Access::Write, live, range);
    }

    fn drop_owner(&self, place: &Place) -> Option<Ty> {
        drop_owner(self.body, self.items, self.sigs, place)
    }

    /// In a closure's body, why `place`, in what it captures, may not be
    /// changed (`what`, "assign to" or "borrow"): a captured variable in
    /// an `Fn` closure, or one captured by value from a binding without
    /// `mut`.
    fn captured_write(&self, place: &Place, what: &str) -> Option<String> {
        let upvars = self.body.upvars.as_ref()?;
        let (field, len) = upvars.of(place)?;
        // Through a reference the captured place holds, the reference
        // decides.
        if place.projection[len..].contains(&ProjectionElem::Deref) {
            return None;
        }
        let name = self.name(place);
        let suffix = if what == "borrow" { " as mutable" } else { "" };
        if upvars.kind == flux_ty::ClosureKind::Fn {
            return Some(format!(
                "cannot {what} `{name}`{suffix}, as it is a captured variable in a `Fn` closure"
            ));
        }
        if !upvars.by_ref[field] && !upvars.mutable[field] {
            let captured = &upvars.names[field];
            let it = if *captured == name {
                "it".to_owned()
            } else {
                format!("`{captured}`")
            };
            return Some(format!(
                "cannot {what} `{name}`{suffix}, as {it} is not declared as mutable"
            ));
        }
        None
    }

    /// The type of the pointer `place` goes through that does not allow
    /// changing what is behind it, if any: writing through `**r` needs
    /// both references to be mutable, but what a `*mut` points to may be
    /// changed however the pointer is reached (`**r` with `r: &*mut T`).
    fn immutable_pointer(&self, place: &Place) -> Option<Ty> {
        for (i, &elem) in place.projection.iter().enumerate().rev() {
            if elem != ProjectionElem::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                projection: place.projection.prefix(i),
            };
            let pointer = self.body.place_ty(&prefix, self.sigs);
            match pointer.kind() {
                TyKind::RawPtr(Mutability::Mut, _) => return None,
                TyKind::Ref(Mutability::Mut, _) => {}
                _ => return Some(pointer),
            }
        }
        None
    }

    /// If the first pointer `place` goes through that does not allow
    /// changing what is behind it is the shared reference an overloaded
    /// dereference or index returned (its type has no `DerefMut` or
    /// `IndexMut`), what rustc calls that: "dereference of `W`".
    fn immutable_overload(&self, place: &Place) -> Option<String> {
        let crate::LocalKind::Overloaded { index, ty } = self.body.locals[place.local].kind else {
            return None;
        };
        let pointer = self.immutable_pointer(place)?;
        let own = self.body.locals[place.local].ty;
        if pointer != own || place.projection.first() != Some(&ProjectionElem::Deref) {
            return None;
        }
        Some(if index {
            format!("an index of `{ty}`")
        } else {
            format!("dereference of `{ty}`")
        })
    }

    /// The type of the pointer the last dereference in `place` goes
    /// through, if any.
    fn last_pointer(&self, place: &Place) -> Option<Ty> {
        let last = place
            .projection
            .iter()
            .rposition(|&e| e == ProjectionElem::Deref)?;
        let prefix = Place {
            local: place.local,
            projection: place.projection.prefix(last),
        };
        Some(self.body.place_ty(&prefix, self.sigs))
    }

    /// A closure's mutable borrow of `place`, used at `range` in it,
    /// where rustc reports one of a binding without `mut` as the use:
    /// "cannot assign to `x`" or "cannot borrow `x` as mutable".
    fn check_capture_borrow(&mut self, place: &Place, range: TextRange, assigned: bool) {
        let before = self.diagnostics.len();
        self.check_mutable_borrow(place, range);
        if assigned && let Some(d) = self.diagnostics.get_mut(before) {
            d.message = d
                .message
                .replacen("cannot borrow", "cannot assign to", 1)
                .replacen("` as mutable,", "`,", 1);
        }
    }

    /// `&mut place` needs a `mut` binding, or a mutable pointer.
    fn check_mutable_borrow(&mut self, place: &Place, range: TextRange) {
        let name = self.name(place);
        if let Some((item, false, whole)) = self.static_of(place) {
            let message = if whole {
                format!("cannot borrow immutable static item `{item}` as mutable")
            } else {
                format!(
                    "cannot borrow `{name}` as mutable, as `{item}` is an immutable static item"
                )
            };
            return self.error(range, message);
        }
        if let Some(message) = self.captured_write(place, "borrow") {
            return self.error(range, message);
        }
        if let Some(what) = self.immutable_overload(place) {
            return self.error(range, format!("cannot borrow data in {what} as mutable"));
        }
        match self.last_pointer(place) {
            Some(_) => {
                if let Some(pointer) = self.immutable_pointer(place) {
                    let message = format!(
                        "cannot borrow `{name}` as mutable, as it is behind {}",
                        pointer_kind(pointer)
                    );
                    self.error(range, message);
                }
            }
            None => {
                if let LocalKind::User {
                    mutable: false,
                    name: local,
                } = self.body.locals[place.local].kind
                {
                    // A part of a binding is named with the binding.
                    let what = if place.projection.is_empty() {
                        "it".to_owned()
                    } else {
                        format!("`{local}`")
                    };
                    let message = format!(
                        "cannot borrow `{name}` as mutable, as {what} is not declared as mutable"
                    );
                    self.error(range, message);
                }
            }
        }
    }

    /// Moving out of `place`, which is behind a pointer.
    fn check_move_out(&mut self, place: &Place, range: TextRange) {
        if let Some((item, _, whole)) = self.static_of(place) {
            let message = if whole {
                format!("cannot move out of static item `{item}`")
            } else {
                format!(
                    "cannot move out of `{}` as `{item}` is a static item",
                    self.name(place)
                )
            };
            return self.error(range, message);
        }
        // Behind the reference an overloaded index or dereference
        // returned: rustc names what was indexed or dereferenced.
        if let crate::LocalKind::Overloaded { index, ty } = self.body.locals[place.local].kind
            && place
                .projection
                .iter()
                .rposition(|&e| e == ProjectionElem::Deref)
                == Some(0)
        {
            let what = if index { "index" } else { "dereference" };
            return self.error(range, format!("cannot move out of {what} of `{ty}`"));
        }
        if let Some(upvars) = &self.body.upvars
            && let Some((_, len)) = upvars.of(place)
            && !place.projection[len..].contains(&ProjectionElem::Deref)
        {
            let message = format!(
                "cannot move out of `{}`, a captured variable in an `{}` closure",
                self.name(place),
                upvars.kind.name()
            );
            return self.error(range, message);
        }
        let behind = match self.last_pointer(place).map(|p| p.kind()) {
            Some(TyKind::Ref(Mutability::Not, _)) => "a shared reference",
            Some(TyKind::Ref(Mutability::Mut, _)) => "a mutable reference",
            _ => "a raw pointer",
        };
        // A variant's field is named with the variant: `r` as enum
        // variant `A`.
        if let Some(at) = place
            .projection
            .iter()
            .rposition(|e| matches!(e, crate::ProjectionElem::Downcast(_)))
            && let crate::ProjectionElem::Downcast(variant) = place.projection[at]
        {
            let mut base = Place {
                local: place.local,
                projection: place.projection.prefix(at),
            };
            let ty = self.body.place_ty(&base, self.sigs);
            if let [rest @ .., crate::ProjectionElem::Deref] = &*base.projection {
                base.projection = rest.into();
            }
            let name = match ty.kind() {
                TyKind::Adt(adt, _) => self.items.structs[adt.strukt].variant(variant).name,
                _ => flux_intern::kw::Empty,
            };
            let message = format!(
                "cannot move out of `{}` as enum variant `{name}` which is behind {behind}",
                self.name(&base)
            );
            self.error(range, message);
            return;
        }
        // rustc names a tuple struct rather than its field: `w`, not
        // `w.0`.
        let mut named = place.clone();
        while let [base @ .., crate::ProjectionElem::Field(_)] = &*named.projection {
            let base = Place {
                local: named.local,
                projection: named.projection.prefix(base.len()),
            };
            let is_tuple_struct = match self.body.place_ty(&base, self.sigs).kind() {
                TyKind::Adt(adt, _) => {
                    self.items.structs[adt.strukt].kind == flux_hir::StructKind::Tuple
                }
                _ => false,
            };
            if !is_tuple_struct {
                break;
            }
            named = base;
        }
        // And the reference it is behind: `w`, not `*w`.
        if named.projection.len() < place.projection.len()
            && let [base @ .., crate::ProjectionElem::Deref] = &*named.projection
        {
            named = Place {
                local: named.local,
                projection: named.projection.prefix(base.len()),
            };
        }
        let message = format!(
            "cannot move out of `{}` which is behind {behind}",
            self.name(&named)
        );
        self.error(range, message);
    }

    /// Checks an access to `place` against the `live` loans.
    fn access(&mut self, place: &Place, access: Access, live: &Live, range: TextRange) {
        let borrowed = &self.borrowed[place.local.index()];
        if borrowed.is_empty() {
            return;
        }
        // Access through a raw pointer reads the pointer's storage. Borrow
        // conflicts within its pointee are the unsafe caller's responsibility.
        let pointer = raw_deref_index(self.body, self.sigs, place).map(|i| Place {
            local: place.local,
            projection: place.projection.prefix(i),
        });
        let (place, access) = pointer
            .as_ref()
            .map_or((place, access), |pointer| (pointer, Access::Read));
        for &id in borrowed {
            let id = id as usize;
            let loan = &self.loans[id].0;
            // Most pairs are of shared borrows, which never conflict.
            let shares = !matches!(access, Access::Move | Access::Write)
                && access != Access::Borrow(Mutability::Mut);
            if shares && loan.mutability == Mutability::Not && !loan.unique && !self.unique_access {
                continue;
            }
            if !self.is_live(id, live) || !overlaps(self.body, self.sigs, place, &loan.place) {
                continue;
            }
            // Overwriting a place leaves what pointers in it point to, and
            // the loans of that, alone (rustc's shallow write).
            if access == Access::Write
                && loan
                    .place
                    .projection
                    .get(place.projection.len()..)
                    .is_some_and(|rest| rest.contains(&ProjectionElem::Deref))
            {
                continue;
            }
            // Accessing a reference's storage does not access the data
            // behind a shared reference (or a raw pointer). In particular,
            // borrowing a struct mutably may replace its `&T` field while
            // a borrow of that field's pointee is still live. A mutable
            // reference's pointee remains protected against deep accesses.
            if (place.projection.len()..loan.place.projection.len()).any(|i| {
                loan.place.projection[i] == ProjectionElem::Deref
                    && matches!(
                        self.body
                            .place_ty(
                                &Place {
                                    local: loan.place.local,
                                    projection: loan.place.projection.prefix(i),
                                },
                                self.sigs,
                            )
                            .kind(),
                        TyKind::Ref(Mutability::Not, _) | TyKind::RawPtr(..)
                    )
            }) {
                continue;
            }
            // A two-phase loan is shared until its call, while what
            // holds it is still to be passed.
            let reserved = loan.two_phase
                && self
                    .regions
                    .liveness
                    .get(self.holders[id].index())
                    .is_some_and(|l| l.contains(live.point));
            let loan_mut = loan.mutability == Mutability::Mut && !reserved;
            let borrow = matches!(access, Access::Borrow(_) | Access::Reserve);
            if shares && !loan_mut && !(borrow && (loan.unique || self.unique_access)) {
                continue;
            }
            let name = self.name(place);
            let message = match access {
                _ if borrow && self.unique_access && loan.unique => {
                    format!("two closures require unique access to `{name}` at the same time")
                }
                _ if borrow && self.unique_access => {
                    format!("closure requires unique access to `{name}` but it is already borrowed")
                }
                Access::Borrow(Mutability::Not) if loan.unique => format!(
                    "cannot borrow `{name}` as immutable because previous closure requires unique access"
                ),
                Access::Borrow(Mutability::Mut) | Access::Reserve if loan.unique => format!(
                    "cannot borrow `{name}` as mutable because previous closure requires unique access"
                ),
                Access::Read => {
                    format!("cannot use `{name}` because it was mutably borrowed")
                }
                Access::Move => format!("cannot move out of `{name}` because it is borrowed"),
                Access::Write => format!("cannot assign to `{name}` because it is borrowed"),
                Access::Borrow(Mutability::Not) => format!(
                    "cannot borrow `{name}` as immutable because it is also borrowed as mutable"
                ),
                Access::Reserve => {
                    format!("cannot borrow `{name}` as mutable more than once at a time")
                }
                Access::Borrow(Mutability::Mut) if loan.mutability == Mutability::Mut => {
                    format!("cannot borrow `{name}` as mutable more than once at a time")
                }
                Access::Borrow(Mutability::Mut) => format!(
                    "cannot borrow `{name}` as mutable because it is also borrowed as immutable"
                ),
            };
            return self.error(range, message);
        }
    }
}

/// The outermost struct `place` is a field of, if it has a `Drop` impl:
/// its fields may not be moved out of (E0509), since its `drop` will
/// see them.
pub(crate) fn drop_owner(
    body: &Body,
    items: &ItemTree,
    sigs: &Signatures,
    place: &Place,
) -> Option<Ty> {
    (0..place.projection.len()).find_map(|len| {
        let base = Place {
            local: place.local,
            projection: place.projection.prefix(len),
        };
        let ty = body.place_ty(&base, sigs);
        match ty.kind() {
            // A `Box`'s contents may be moved out of, as in rustc.
            TyKind::Adt(..) if place.projection.get(len) == Some(&ProjectionElem::BoxDeref) => None,
            TyKind::Adt(adt, _)
                if flux_solve::traits::drop_impl(items, sigs, adt.strukt).is_some() =>
            {
                Some(ty)
            }
            _ => None,
        }
    })
}

/// "a `&` reference" or "a `*const` pointer".
fn pointer_kind(pointer: Ty) -> &'static str {
    match pointer.kind() {
        TyKind::RawPtr(..) => "a `*const` pointer",
        _ => "a `&` reference",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liveness_transfer_preserves_kills_order_and_duplicate_uses() {
        let local = |i| Local::from_raw(i);
        let place = |i| Place::from(local(i));
        let mut events = Vec::new();
        statement_transfer(
            &StatementKind::Assign(
                place(0),
                Rvalue::Aggregate(
                    crate::AggregateKind::Tuple,
                    vec![
                        Operand::Copy(place(1)),
                        Operand::Move(place(0)),
                        Operand::Copy(place(1)),
                    ],
                ),
            ),
            &mut |l, live| events.push((l, live)),
        );
        assert_eq!(
            events,
            [
                (local(0), false),
                (local(1), true),
                (local(0), true),
                (local(1), true)
            ]
        );
        events.clear();
        terminator_transfer_with_drops(
            &TerminatorKind::CallIndirect {
                callee: Operand::Copy(place(0)),
                args: vec![Operand::Copy(place(1)), Operand::Move(place(0))],
                dest: place(0),
                target: None,
            },
            &mut |l, live| events.push((l, live)),
            true,
        );
        assert_eq!(
            events,
            [
                (local(0), false),
                (local(0), true),
                (local(1), true),
                (local(0), true)
            ]
        );
        events.clear();
        statement_transfer(
            &StatementKind::Assign(
                place(0),
                Rvalue::Ref {
                    raw: false,
                    mutability: Mutability::Not,
                    place: place(1).project(ProjectionElem::Deref),
                    two_phase: false,
                },
            ),
            &mut |l, live| events.push((l, live)),
        );
        assert_eq!(
            events,
            [(local(0), false), (local(1), true), (local(1), true)]
        );
    }
}
