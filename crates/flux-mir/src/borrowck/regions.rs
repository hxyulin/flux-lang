//! Region inference, as rustc's NLL borrow checker does it.
//!
//! Every region slot of every local's type gets a *region variable*, and
//! so does each borrow and each lifetime of each call's callee. A region
//! is a set of points (each statement and terminator is one) and of
//! *end markers*, one per universal region: `'static` and the
//! function's lifetime parameters, which hold everywhere in the body
//! and beyond it. Two kinds of constraints give regions their points:
//!
//! - *Liveness*: where a local may still be used (read, or dropped),
//!   every region in its type contains that point.
//! - *Outlives*, `'a: 'b`, from the types of assignments, borrows,
//!   aggregates and calls (subtyping, with each type's variance), from
//!   reborrows (`&*r` needs `r`'s region), and from the callee's bounds
//!   and the outlives requirements its types imply: `'a`'s value
//!   includes `'b`'s.
//!
//! Outlives constraints form a graph whose strongly connected components
//! share their values, computed bottom-up. A universal region whose
//! value has another's end marker must outlive it, which the function's
//! bounds must say ("lifetime may not live long enough"). A loan is in
//! scope from where it is made at every point its region contains that
//! is reachable without leaving the region or passing a write that
//! overwrites what it borrows; [`super`] checks each access against the
//! loans in scope at its point.
//!
//! Signatures' lifetimes come from [`flux_ty::regions`]. A closure's
//! body treats every lifetime of its captures, parameters and return
//! type as a universal region of its own, and how they must relate are
//! its requirements: of what it captures where it is made, and of its
//! parameters and result where it is called, or where a callee's
//! `Fn`-family bound says how it calls it. Where a signature's
//! lifetimes cannot be matched to an instance's types (an associated
//! type no `impl` block decides, say), the instance's are fresh regions
//! that everything in the call's inputs outlives.

use flux_hir::{Diagnostic, ItemTree};
use flux_syntax::TextRange;
use flux_ty::regions::{
    Outlives, ProjectionOutlives, Region, TraitRefRegions, Variance, trait_requires_static_self,
};
use flux_ty::{AliasTy, Mutability, Signatures, Ty, TyKind, async_fn_trait_kind, is_call_trait};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::bitset::BitSet;
use crate::interval::IntervalSet;
use crate::{
    AggregateKind, BasicBlock, Body, Local, Operand, Place, ProjectionElem, Rvalue, StatementKind,
    TerminatorKind,
};

mod callable;
mod callable_outputs;
mod closure_types;
mod opaque_outputs;
mod ordinary;
mod ranked_projections;
use callable::PointerCheck;
use callable_outputs::ProjectionInputRecipe;
use ordinary::{OrdinaryGoal, OrdinaryWork};
mod rows;
use rows::RegionRow;
mod adt_bounds;
mod associated_types;
mod families;
mod header_patterns;
mod normalization;
mod quantified_objects;
mod signature_projections;
mod source_signatures;
pub(crate) use signature_projections::check_signature_projection_requirements;
mod structural;
pub(crate) use adt_bounds::check_adt_declarations;
pub(crate) use associated_types::impl_associated_values_match;

mod bounds;
mod constraints;
mod impl_proofs;
mod opaque;
mod solver;
pub(super) use solver::Adjacency;
use solver::blame_path;
#[cfg(test)]
use solver::{EndSet, tarjan};
/// A region variable.
pub(crate) type Var = u32;

/// Owned temporary slots, so constraint generation can mutate `Cx` while
/// reading them. Most types have at most four regions; larger lists spill.
type Slots = SmallVec<[Var; 4]>;

/// `'static`, always the first.
const STATIC: Var = 0;
// Declaration proofs cross the same nested containers as signature proofs.
const DECLARATION_RECURSION_LIMIT: u32 = 128;

#[derive(Clone, Copy)]
enum UniversalRelationMode {
    Rigid,
    ClosureRequirements,
}

/// Calls prove input well-formedness; reification compares independent
/// binders while retaining the item's explicit and trait obligations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionUse {
    Call,
    Reification,
    /// Associated Output equality keeps exactly the declared input binders.
    CallableEquality,
}

/// Stored items retain owner, early-bound, and type argument rows. For
/// immediate reification the pointer proof can fix the owner's variables.
enum ItemRegions<'a> {
    Stored(&'a [Var]),
    Owner(&'a [Var]),
}

/// Why a constraint exists, for choosing what to blame in an error, in
/// rustc's order of preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Category {
    Return,
    /// What an opaque type's hidden type must outlive.
    OpaqueType,
    /// What a closure's body requires, as a bound it is passed for says
    /// it is called: rustc's `from_closure`, whose escaping borrows are
    /// E0597 rather than E0373. Blamed before the call that passes it.
    ClosureBounds,
    CallArgument,
    Assignment,
    Boring,
}

#[derive(Debug, Clone, Copy)]
struct Constraint {
    sup: Var,
    sub: Var,
    category: Category,
    range: TextRange,
}

/// Body constraints are append-only. Index new edges once and reuse the
/// index and traversal storage across speculative caller-bound checks.
#[derive(Default)]
struct CallerReachability {
    edges: CallerEdges,
    baseline: Option<CallerBaseline>,
}

/// The constraints leaving each variable, and those entering it, as linked
/// lists. Constraints are only ever added.
#[derive(Default)]
struct CallerEdges {
    heads: Vec<u32>,
    next: Vec<u32>,
    entering_heads: Vec<u32>,
    entering_next: Vec<u32>,
}

impl CallerEdges {
    const NO_EDGE: u32 = u32::MAX;

    fn prepare(&mut self, vars: usize, constraints: &[Constraint]) {
        self.heads.resize(vars, Self::NO_EDGE);
        self.entering_heads.resize(vars, Self::NO_EDGE);
        for (i, edge) in constraints.iter().enumerate().skip(self.next.len()) {
            let push = |head: &mut u32| std::mem::replace(head, i as u32);
            self.next.push(push(&mut self.heads[edge.sup as usize]));
            self.entering_next
                .push(push(&mut self.entering_heads[edge.sub as usize]));
        }
    }

    /// What `v` directly outlives.
    fn below(&self, constraints: &[Constraint], v: Var) -> impl Iterator<Item = Var> {
        chain(&self.heads, &self.next, v).map(|edge| constraints[edge].sub)
    }

    /// What directly outlives `v`.
    fn above(&self, constraints: &[Constraint], v: Var) -> impl Iterator<Item = Var> {
        chain(&self.entering_heads, &self.entering_next, v).map(|edge| constraints[edge].sup)
    }
}

fn chain(heads: &[u32], next: &[u32], v: Var) -> impl Iterator<Item = usize> {
    let edge = |edge: u32| (edge != CallerEdges::NO_EDGE).then_some(edge as usize);
    std::iter::successors(edge(heads[v as usize]), move |&i| edge(next[i]))
}

/// Each row records what a caller universal reaches through committed edges.
/// A speculative equality expands only the difference and then undoes it.
struct CallerBaseline {
    roots: Vec<Var>,
    rows: Vec<BitSet>,
    checked_edges: usize,
    fits: bool,
}

/// The points of a body: each block's statements, then its terminator.
pub(crate) struct Points {
    pub start: Vec<u32>,
    pub total: u32,
}

impl Points {
    pub fn new(body: &Body) -> Points {
        let mut start = Vec::with_capacity(body.blocks.len());
        let mut total = 0;
        for data in body.blocks.values() {
            start.push(total);
            total += data.statements.len() as u32 + 1;
        }
        Points { start, total }
    }

    pub fn point(&self, block: BasicBlock, index: usize) -> u32 {
        self.start[block.index()] + index as u32
    }

    /// The point of block `block`'s terminator.
    fn end(&self, block: usize) -> u32 {
        self.start
            .get(block + 1)
            .map_or(self.total - 1, |&next| next - 1)
    }
}

/// Lazy constraint-graph BFS state for explaining escaping loans only when a
/// borrow error is actually reported.
struct BlameGraph {
    vars: u32,
    constraints: Vec<Constraint>,
    by_sup: std::cell::OnceCell<Adjacency>,
}

impl BlameGraph {
    fn by_sup(&self) -> &Adjacency {
        self.by_sup.get_or_init(|| {
            Adjacency::new(
                self.vars as usize,
                self.constraints
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (c.sup, i as u32)),
            )
        })
    }

    fn blame(&self, from: Var, to: Var) -> (Category, TextRange) {
        let by_sup = self.by_sup();
        blame_path(self.vars as usize, &self.constraints, by_sup, from, to)
    }
}

/// What region inference gives the borrow checker.
pub(crate) struct Regions {
    pub points: Points,
    /// The points where each loan is in scope.
    pub loan_scopes: Vec<IntervalSet>,
    /// For each loan whose region must outlive the function, `(loan_var, universal_var)`
    /// resolved lazily through [`Self::escape`].
    loan_escapes: Vec<Option<(Var, Var)>>,
    blame: Option<BlameGraph>,
    /// Lifetimes that do not outlive what they must.
    pub errors: Vec<Diagnostic>,
    /// A closure's body's requirements of its creator.
    pub requirements: ClosureRequirements,
    /// The points where each local that holds references is live.
    pub liveness: Vec<IntervalSet>,
}

impl Regions {
    /// For a loan whose region must outlive the function (it flows into what
    /// the function returns, or into what a parameter points to), the
    /// constraint blamed: its category and range. Computed lazily on demand.
    pub(crate) fn escape(&self, id: usize) -> Option<(Category, TextRange)> {
        let (from, to) = self.loan_escapes.get(id).copied().flatten()?;
        Some(
            self.blame
                .as_ref()
                .expect("escaping loan carries blame graph")
                .blame(from, to),
        )
    }
}

/// A lifetime a closure is given, by where it is: in the reference to
/// itself its method takes (`&self` of `Fn::call`), in what it captures,
/// in its parameters or in its return type, each numbered among those
/// slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ext {
    Static,
    /// A named lifetime of the enclosing function, before closure-local slots.
    Parent(flux_hir::FunctionId, u32),
    SelfRef,
    Upvar(u32),
    Arg(u32),
    Ret(u32),
}

/// How the lifetimes a closure is given must relate, as its body
/// requires: `a: b` for each `(a, b)`, which its creator checks where
/// it makes the closure (for what it captures) and where it calls it.
#[derive(Debug, Clone, Default)]
pub struct ClosureRequirements {
    pub outlives: Vec<(Ext, Ext, TextRange)>,
    /// Abstract components in the defining parent's generic namespace.
    pub type_outlives: Vec<(Ty, Ext, TextRange)>,
}

/// Each closure's requirements, found from its body.
pub type Requirements = FxHashMap<flux_ty::ClosureId, ClosureRequirements>;

/// A loan as region inference needs it.
pub(crate) struct LoanInfo<'a> {
    pub place: &'a Place,
    pub block: BasicBlock,
    pub statement: usize,
}

/// Infers the regions of `body`, whose loans are `loans`, in the order
/// of the statements that make them.
pub(crate) fn infer(
    body: &Body,
    items: &ItemTree,
    sigs: &Signatures,
    loans: &[LoanInfo<'_>],
    requirements: &Requirements,
    enclosing_function: Option<flux_hir::FunctionId>,
) -> Regions {
    let mut cx = Cx::new(body, items, sigs, requirements);
    cx.universal_regions();
    if let Some(function) = enclosing_function {
        cx.inherit_static_parameter_bounds(function);
    }
    Ty::with_substitution_cache(|| cx.generate());
    cx.member_constraints();
    let points = Points::new(body);
    let liveness = cx.liveness(&points, true);
    let uses = cx.liveness(&points, false);
    let solution = cx.solve(&points, &liveness, &uses);
    let mut errors = cx.check_universal(&solution);
    // A type that may not live long enough where a lifetime already
    // does not is the same error, which rustc reports once.
    let type_errors = cx.check_type_tests(&solution);
    let regions_at: Vec<TextRange> = errors.iter().map(|d| d.range).collect();
    errors.extend(
        type_errors
            .into_iter()
            .filter(|d| !regions_at.contains(&d.range)),
    );
    errors.append(&mut cx.errors);
    let loan_scopes = cx.loan_scopes(&points, &solution, loans);
    let loan_escapes: Vec<Option<(Var, Var)>> = (0..loans.len())
        .map(|i| {
            let var = cx.loan_vars[i];
            let value = &solution.values[solution.scc[var as usize] as usize];
            let target = value.ends.first()?;
            Some((var, cx.universal[target as usize].0))
        })
        .collect();
    let blame = loan_escapes
        .iter()
        .any(Option::is_some)
        .then(|| BlameGraph {
            vars: cx.vars,
            constraints: std::mem::take(&mut cx.constraints),
            by_sup: std::mem::take(&mut cx.by_sup),
        });
    Regions {
        points,
        loan_scopes,
        loan_escapes,
        blame,
        errors,
        liveness,
        requirements: ClosureRequirements {
            outlives: std::mem::take(&mut cx.own_requirements),
            type_outlives: std::mem::take(&mut cx.own_type_requirements),
        },
    }
}

/// Split nested opaque outputs at matching return constructors. Region rows
/// include each constructor's own slots before its type argument slots.
type ReturnComponent = (Ty, Vec<Var>, Ty, Vec<Var>);

fn return_components(
    items: &ItemTree,
    required: Ty,
    theirs: &[Var],
    actual: Ty,
    mine: &[Var],
    normalize: &impl Fn(Ty) -> Ty,
) -> Option<Vec<ReturnComponent>> {
    if matches!(required.kind(), TyKind::Opaque(_)) || !required.has_opaques() {
        return Some(vec![(required, theirs.to_vec(), actual, mine.to_vec())]);
    }
    if !flux_solve::fn_regions::same_shape(
        required.map_children(|_| Ty::ERROR),
        actual.map_children(|_| Ty::ERROR),
    ) {
        return None;
    }
    let own = match required.kind() {
        TyKind::Adt(adt, _) => items.structs[adt.strukt].generics.lifetimes.len(),
        TyKind::Ref(..) => 1,
        TyKind::Tuple(_) | TyKind::Array(..) | TyKind::RawPtr(..) | TyKind::Slice(_) => 0,
        _ => return None,
    };
    let (mut a, mut b) = (own, own);
    let mut out = Vec::new();
    if own != 0 {
        out.push((
            required.map_children(|_| Ty::UNIT),
            theirs.get(..own)?.to_vec(),
            actual.map_children(|_| Ty::UNIT),
            mine.get(..own)?.to_vec(),
        ));
    }
    let selected = |ty: Ty| {
        // Signature instantiation emits the selected projection's rows.
        // An opaque's rows still use its original arguments and bounds.
        if ty.has_opaques() { ty } else { normalize(ty) }
    };
    for (required, actual) in required.children().zip(actual.children()) {
        let required = selected(required);
        let actual = selected(actual);
        let n = flux_ty::regions::slots(items, required);
        let m = flux_ty::regions::slots(items, actual);
        out.extend(return_components(
            items,
            required,
            theirs.get(a..a + n)?,
            actual,
            mine.get(b..b + m)?,
            normalize,
        )?);
        a += n;
        b += m;
    }
    (a == theirs.len() && b == mine.len()).then_some(out)
}

/// Whether method `method` of `impl` block `imp`, which implements
/// `trait_fn`, asks no more of its lifetimes than the trait's method
/// does, as rustc's `compare_impl_method` checks: calls through the
/// trait assume only the trait's signature. Its parameters must accept
/// what the trait's are given, and what it returns must be what the
/// trait's says, for every choice of the trait method's lifetimes,
/// given what the trait's signature and the block say of them.
pub(crate) fn impl_method_matches(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    method: flux_hir::FunctionId,
    trait_fn: flux_hir::FunctionId,
) -> bool {
    let (Some(ir), Some(tr), Some(block)) = (
        sigs.regions.fns.get(method),
        sigs.regions.fns.get(trait_fn),
        sigs.regions.impls.get(imp),
    ) else {
        return true;
    };
    if sigs.impl_traits.get(imp).is_none() {
        return true;
    }
    let Some(selected) = flux_ty::regions::selected_method_signature(items, sigs, imp, method)
    else {
        return false;
    };
    let body = Body::empty(Some(method));
    let none = Requirements::default();
    let mut cx = Cx::new(&body, items, sigs, &none);
    // The universal regions: `'static`, the block's lifetimes, and the
    // trait method's; the method's own are to be found.
    let method_equalities = cx.normalization.projections().to_vec();
    let Some((block_vars, header_goals)) = cx.impl_header_environment(imp) else {
        return false;
    };
    *cx.normalization.projections_mut() = method_equalities;
    let owner = ir.owner as usize;
    if block_vars.len() != owner {
        return false;
    }
    let trait_owner = tr.owner as usize;
    if block.trait_lifetimes.len() != trait_owner {
        return false;
    }
    let trait_vars: Vec<Var> = (trait_owner..tr.names.len())
        .map(|i| cx.new_universal(format!("'t{i}")))
        .collect();
    let own_vars: Vec<Var> = (owner..ir.names.len()).map(|_| cx.fresh()).collect();
    let map_impl = |r: Region| match r {
        Region::Static => Some(STATIC),
        Region::Param(i) if (i as usize) < owner => block_vars.get(i as usize).copied(),
        Region::Param(i) => own_vars.get(i as usize - owner).copied(),
        Region::Erased | Region::Late(_) => None,
    };
    // The trait's owner parameters are instantiated by the impl header,
    // not fresh universal lifetimes. Only the method's own lifetimes are
    // universal here: `impl<'x> Tr<'x>` maps the trait's `'a` to `'x`.
    let map_trait = |r: Region| match r {
        Region::Static => Some(STATIC),
        Region::Param(i) if (i as usize) < trait_owner => block
            .trait_lifetimes
            .get(i as usize)
            .copied()
            .and_then(map_impl),
        Region::Param(i) => trait_vars.get(i as usize - trait_owner).copied(),
        Region::Erased | Region::Late(_) => None,
    };
    // Explicit method predicates make their referenced lifetimes early-bound.
    // Their generic identity must match before late-bound variance is checked.
    let (Some(impl_early), Some(trait_early)) = (
        flux_ty::regions::method_early_lifetimes(items, sigs, method),
        flux_ty::regions::method_early_lifetimes(items, sigs, trait_fn),
    ) else {
        return false;
    };
    if impl_early.len() != trait_early.len() {
        return false;
    }
    for (impl_index, trait_index) in impl_early.into_iter().zip(trait_early) {
        let (Some(a), Some(b)) = (
            map_impl(Region::Param(impl_index)),
            map_trait(Region::Param(trait_index)),
        ) else {
            return false;
        };
        cx.outlives(a, b, Category::Boring, TextRange::default());
        cx.outlives(b, a, Category::Boring, TextRange::default());
    }
    // What the block's bounds and the method's say associated types are.
    let declared = sigs
        .impl_projections
        .get(imp)
        .map_or(&[][..], |p| p)
        .iter()
        .zip(block.projections.iter())
        .chain(
            sigs.fn_projections
                .get(method)
                .map_or(&[][..], |p| p)
                .iter()
                .zip(ir.projections.iter()),
        );
    for (p, table) in declared {
        let mut map = map_impl;
        if !table.is_empty()
            && let Some(vars) = cx.instantiate_sig(p.ty, table, &mut map, &[], &[])
        {
            cx.env_regions.push((p.alias, vars));
        }
    }
    // The trait's signature for the block's types: `Self` and the
    // trait's parameters are the block's, the method's own parameters
    // the impl method's.
    let impl_params = items.impls[imp].generics.params.len() as u32;
    let mut args = Vec::new();
    let mut arg_vars = Vec::new();
    let header = std::iter::once((sigs.impls[imp], block.self_ty.as_ref())).chain(
        selected
            .trait_args
            .iter()
            .map(|arg| (arg.ty, arg.regions.as_ref())),
    );
    for (ty, row) in header {
        // A default argument can retain its projection input in the written
        // header. Substitute Self and the trait arguments with output rows.
        let mut map = |r| Some(map_impl(r).unwrap_or(STATIC));
        let Some(vars) = cx.instantiate_sig(ty, row, &mut map, &[], &[]) else {
            return false;
        };
        let ty = cx.normalize(ty);
        if vars.len() != cx.slots(ty) as usize {
            return false;
        }
        args.push(ty);
        arg_vars.push(vars);
    }
    let own_types = items.functions[method].generics.params.iter();
    args.extend(
        own_types
            .enumerate()
            .map(|(j, p)| Ty::param(impl_params + j as u32, p.name)),
    );
    let (impl_sig, trait_sig) = (&sigs.fns[method], &sigs.fns[trait_fn]);
    let range = TextRange::default();
    let mut map_i = map_impl;
    let mut map_t = map_trait;
    let count = impl_sig.params.len().min(trait_sig.params.len());
    let mut known_implied: Vec<(Var, Var)> = Vec::new();
    for i in 0..count {
        let ty = cx.normalize(selected.params[i].ty);
        let mine = cx.instantiate_sig(
            selected.params[i].ty,
            &selected.params[i].regions,
            &mut map_i,
            &[],
            &[],
        );
        let theirs = cx.instantiate_sig(
            trait_sig.params[i],
            &tr.params[i],
            &mut map_t,
            &args,
            &arg_vars,
        );
        match (mine, theirs) {
            (Some(mine), Some(theirs)) => {
                // The trait's parameter, for the block's types, is well
                // formed: what it implies is known (`&'t0 Guard<'a, T>`
                // that `'a: 't0`), as rustc's `compare_impl_method`
                // assumes.
                let instance = cx.normalize(trait_sig.params[i].subst(&args));
                let mut implied = Vec::new();
                flux_ty::regions::implied_outlives(items, sigs, instance, &theirs, &mut implied);
                for p in implied {
                    match p {
                        Outlives::Region(a, b) => known_implied.push((a, b)),
                        Outlives::Type(ty, region) => cx.known_types.push((ty, region)),
                    }
                }
                cx.known_pairs.extend(known_implied.iter().copied());
                cx.close_known();
                cx.relate_types(
                    instance,
                    &theirs,
                    ty,
                    &mine,
                    Variance::Covariant,
                    Category::Boring,
                    range,
                )
            }
            _ => return false,
        }
    }
    let mine = cx.instantiate_sig(selected.ret.ty, &selected.ret.regions, &mut map_i, &[], &[]);
    let theirs = cx.instantiate_sig(trait_sig.ret, &tr.ret, &mut map_t, &args, &arg_vars);
    match (mine, theirs) {
        (Some(mine), Some(theirs)) => {
            let Some(outputs) = return_components(
                items,
                trait_sig.ret.subst(&args),
                &theirs,
                selected.ret.ty,
                &mine,
                &|ty| cx.normalize(ty),
            ) else {
                return false;
            };
            for (required_ty, theirs, actual_ty, mine) in outputs {
                if let TyKind::Opaque(required) = required_ty.kind() {
                    // Compare the promised output rows rather than treating the
                    // trait and implementation's independent capture lists as
                    // the same opaque identity.
                    let mut available = header_goals.clone();
                    // The trait promises its method bounds to the returned
                    // opaque value as well as to the method body. Carry the
                    // bounds that need no region substitution into proofs of
                    // the impl's hidden return type.
                    for ((predicate, subject), rows) in sigs
                        .fn_predicates
                        .get(trait_fn)
                        .into_iter()
                        .flatten()
                        .zip(tr.bound_selfs.iter())
                        .zip(tr.bound_traits.iter())
                    {
                        let predicate = predicate.subst(&args);
                        if subject.is_empty()
                            && rows.bound == 0
                            && rows.lifetimes.is_empty()
                            && rows.args.iter().all(|row| row.is_empty())
                            && cx.slots(predicate.self_ty) == 0
                            && predicate.trait_ref.args.iter().all(|&ty| cx.slots(ty) == 0)
                        {
                            // The hidden return can use represented supertraits
                            // of that assumption, such as `S: Socket` giving
                            // `S: Send` for a captured async parameter.
                            let _ = cx.impl_super_goals(
                                ImplRegionGoal {
                                    predicate,
                                    lifetimes: Vec::new(),
                                    vars: vec![Vec::new(); 1 + predicate.trait_ref.args.len()],
                                    bound: Vec::new(),
                                },
                                &mut available,
                                0,
                            );
                        }
                    }
                    if let TyKind::Opaque(actual) = actual_ty.kind() {
                        let Some(bounds) = cx.instantiate_opaque_goals(
                            actual,
                            &mine,
                            (actual_ty, &mine),
                            None,
                            &[],
                        ) else {
                            return false;
                        };
                        available.extend(bounds);
                    }
                    let Some(direct) = cx.instantiate_opaque_goals(
                        required,
                        &theirs,
                        (actual_ty, &mine),
                        Some(actual_ty),
                        &available,
                    ) else {
                        return false;
                    };
                    for goal in &direct {
                        if !cx.impl_prove_super(goal, &available, 0) {
                            return false;
                        }
                    }
                    available.extend_from_slice(&direct);
                    let Some(goals) = cx.instantiate_opaque_goals(
                        required,
                        &theirs,
                        (actual_ty, &mine),
                        None,
                        &available,
                    ) else {
                        return false;
                    };
                    for goal in &goals {
                        if !cx.impl_prove_super(goal, &available, 0) {
                            return false;
                        }
                    }
                    let Some(opaque_sig) = sigs
                        .opaques
                        .get(required.function)
                        .and_then(|sigs| sigs.get(required.index as usize))
                    else {
                        return false;
                    };
                    let opaque_args = flux_solve::traits::opaque_args(required);
                    for projection in opaque_sig.projections.iter().map(|p| p.subst(&opaque_args)) {
                        let alias = projection.alias.map_args(|arg| {
                            arg.map_opaques(&mut |opaque| {
                                if opaque == required {
                                    actual_ty
                                } else {
                                    Ty::opaque(opaque)
                                }
                            })
                        });
                        let mut rows = vec![Vec::new(); alias.args.len()];
                        rows[0] = mine.clone();
                        if alias.args[1..].iter().any(|&ty| cx.slots(ty) != 0) {
                            if !cx.is_fn_output(alias) {
                                return false;
                            }
                            // The proved FnOnce bound owns the callable's
                            // input rows, including its fresh late lifetimes.
                            let predicate = flux_solve::traits::alias_predicate(alias);
                            let mut owners =
                                direct.iter().filter(|goal| goal.predicate == predicate);
                            let Some(owner) = owners.next() else {
                                return false;
                            };
                            if owners.next().is_some() {
                                return false;
                            }
                            rows.clone_from(&owner.vars);
                        }
                        let input = rows.get(1).map_or(&[][..], Vec::as_slice);
                        let Some(expected) =
                            cx.opaque_projection(required, projection.alias, &theirs, input)
                        else {
                            return false;
                        };
                        let Some(actual) = cx.normalize_regions(alias, &rows, 0) else {
                            return false;
                        };
                        if actual.len() != expected.len() {
                            return false;
                        }
                        for (actual, expected) in actual.into_iter().zip(expected) {
                            cx.outlives(actual, expected, Category::Boring, range);
                            cx.outlives(expected, actual, Category::Boring, range);
                        }
                    }
                    let Some(decl) = tr.opaques.get(required.index as usize) else {
                        return false;
                    };
                    if !decl.projection_bounds.is_empty() {
                        let Some(inputs) =
                            cx.opaque_instantiation(required, &theirs, (actual_ty, &mine))
                        else {
                            return false;
                        };
                        if !cx.prove_projection_bounds(
                            &decl.projection_bounds,
                            &inputs.lifetimes,
                            &inputs.args,
                            &inputs.rows,
                            &available,
                            range,
                        ) {
                            return false;
                        }
                    }
                    for &bound in &decl.outlives {
                        let Some(bound) = map_trait(bound) else {
                            return false;
                        };
                        // The hidden type is checked against its own outlives
                        // promises, even if its capture list names other regions.
                        if let TyKind::Opaque(actual) = actual_ty.kind()
                            && actual.function == method
                            && let Some(declaration) = ir.opaques.get(actual.index as usize)
                            && declaration
                                .outlives
                                .iter()
                                .copied()
                                .filter_map(map_impl)
                                .any(|promise| promise == STATIC || promise == bound)
                        {
                            continue;
                        }
                        cx.stored_type_outlives(actual_ty, &mine, bound, Category::Boring, range);
                    }
                } else {
                    cx.relate_types(
                        cx.normalize(actual_ty),
                        &mine,
                        cx.normalize(required_ty),
                        &theirs,
                        Variance::Covariant,
                        Category::Boring,
                        range,
                    );
                }
            }
        }
        _ => return false,
    }
    // What the method assumes must follow.
    for p in ir.outlives.iter() {
        match *p {
            Outlives::Region(a, b) => {
                if let (Some(a), Some(b)) = (map_impl(a), map_impl(b)) {
                    cx.outlives(a, b, Category::Boring, range);
                }
            }
            Outlives::Type(ty, region) => {
                // Explicit outlives clauses on captured projections retain
                // their signature gate. Such entries here are implied by
                // parameter formation, whose occurrence rows were compared
                // above; an erased Ty cannot represent that input domain.
                if matches!(ty.kind(), TyKind::Alias(alias)
                    if flux_ty::regions::has_projection_inputs(items, alias))
                {
                    continue;
                }
                let Some(region) = map_impl(region) else {
                    return false;
                };
                cx.type_outlives(ty, region, range);
            }
        }
    }
    // What is known: the trait method's bounds and the block's.
    for p in tr.outlives.iter() {
        match *p {
            Outlives::Region(a, b) => {
                if let (Some(a), Some(b)) = (map_trait(a), map_trait(b)) {
                    cx.known_pairs.push((a, b));
                }
            }
            Outlives::Type(ty, region) => {
                let Some(region) = map_trait(region) else {
                    return false;
                };
                // A trait parameter can become a compound type in the impl
                // header. Preserve its bound on each outlives component,
                // just as type_outlives decomposes the matching obligation.
                let original = ty;
                let instance = original.subst(&args);
                // Preserve the trait's promise on a region-free projection
                // itself. Its concrete type can hide more projection rows
                // than an erased outlives test can recover.
                if matches!(instance.kind(), TyKind::Alias(alias)
                    if !flux_ty::regions::has_projection_inputs(items, alias))
                {
                    cx.known_types.push((instance, region));
                }
                let ty = cx.normalize(instance);
                let mut map = map_trait;
                if let Some(rows) = cx.instantiate_sig(original, &[], &mut map, &args, &arg_vars)
                    && rows.len() == cx.slots(ty) as usize
                {
                    // The declaration promises `Self: 'b` even when Self is
                    // replaced by a reference in this impl. Its represented
                    // reference lifetimes are bounds too, not only its generic
                    // type components. Reuse formation rules so projection
                    // selection inputs do not become stored output lifetimes.
                    let mut borrowed = vec![region];
                    borrowed.extend(rows);
                    let mut implied = Vec::new();
                    flux_ty::regions::implied_outlives(
                        items,
                        sigs,
                        Ty::new(TyKind::Ref(Mutability::Not, ty)),
                        &borrowed,
                        &mut implied,
                    );
                    for fact in implied {
                        match fact {
                            Outlives::Region(a, b) => cx.known_pairs.push((a, b)),
                            Outlives::Type(component, bound) => {
                                cx.known_types.push((component, bound))
                            }
                        }
                    }
                }
                for component in flux_ty::regions::outlives_type_components(items, sigs, ty) {
                    cx.known_types.push((component, region));
                }
            }
        }
    }
    for p in block.outlives.iter() {
        if let Outlives::Region(a, b) = *p
            && let (Some(a), Some(b)) = (map_impl(a), map_impl(b))
        {
            cx.known_pairs.push((a, b));
        }
    }
    cx.assume_projection_bounds(&block.projection_bounds, map_impl);
    cx.known_pairs.extend(known_implied);
    cx.close_known();
    let region_dependent_bounds = sigs
        .fn_predicates
        .get(method)
        .into_iter()
        .flatten()
        .any(|&predicate| cx.requires_lifetime_proof(predicate, &mut FxHashSet::default(), 0));
    let compare_method_bounds = region_dependent_bounds
        || ir
            .bound_traits
            .iter()
            .chain(tr.bound_traits.iter())
            .any(|bound| bound.bound != 0);
    let method_selections = selected.header_selection_count < selected.selections.len();
    let mut method_goals = Vec::new();
    if compare_method_bounds || method_selections {
        let impl_lifetimes = (0..ir.names.len())
            .map(|i| map_impl(Region::Param(i as u32)))
            .collect::<Option<Vec<_>>>();
        let trait_lifetimes = (0..tr.names.len())
            .map(|i| map_trait(Region::Param(i as u32)))
            .collect::<Option<Vec<_>>>();
        let (Some(impl_lifetimes), Some(trait_lifetimes)) = (impl_lifetimes, trait_lifetimes)
        else {
            return false;
        };
        let mut type_rows = arg_vars.clone();
        for &ty in args.iter().skip(type_rows.len()) {
            let count = cx.slots(ty);
            type_rows.push(cx.fresh_list(count));
        }
        let mut env = Vec::new();
        for (predicates, rows, bounds, life, substitution, type_vars) in [
            (
                sigs.fn_predicates.get(trait_fn).map_or(&[][..], |p| p),
                &tr.bound_selfs,
                &tr.bound_traits,
                &trait_lifetimes[..],
                &args[..],
                &type_rows[..],
            ),
            (
                sigs.impl_predicates.get(imp).map_or(&[][..], |p| p),
                &block.bound_selfs,
                &block.bound_traits,
                &impl_lifetimes[..owner],
                &[][..],
                &[][..],
            ),
        ] {
            for ((&predicate, row), bound) in predicates.iter().zip(rows.iter()).zip(bounds.iter())
            {
                let Some(goal) = cx.impl_region_goal_with_proof(
                    predicate,
                    row,
                    bound,
                    life,
                    substitution,
                    type_vars,
                    Some((&header_goals, 0)),
                    false,
                ) else {
                    return false;
                };
                if !cx.impl_super_goals(goal, &mut env, 0) {
                    return false;
                }
            }
        }
        if compare_method_bounds {
            for ((&predicate, row), bound) in sigs
                .fn_predicates
                .get(method)
                .into_iter()
                .flatten()
                .zip(ir.bound_selfs.iter())
                .zip(ir.bound_traits.iter())
            {
                let Some(goal) = cx.impl_region_goal_with_proof(
                    predicate,
                    row,
                    bound,
                    &impl_lifetimes,
                    &[],
                    &[],
                    Some((&env, 0)),
                    false,
                ) else {
                    return false;
                };
                if !cx.impl_prove_super(&goal, &env, 0) {
                    return false;
                }
            }
        }
        if method_selections {
            method_goals.extend_from_slice(&header_goals);
            method_goals.extend(env);
        }
        cx.close_known();
    }
    // Prove each original occurrence in its declaration scope. Method
    // signature selections can use the trait method's own bound on a type
    // parameter. The enclosing impl header has no such assumption.
    for (index, (alias, table)) in selected.selections.iter().enumerate() {
        let mut at = 0;
        let mut vars = Vec::new();
        for &ty in alias.args {
            let count = flux_ty::regions::slots(items, ty);
            let Some(row) = table.get(at..at + count) else {
                return false;
            };
            let output = cx.normalize(ty);
            let instantiated =
                if matches!(ty.kind(), TyKind::Alias(_)) && output != ty && cx.slots(output) == 0 {
                    // The goal still names the original owner. Keep its input
                    // row until the declaration's output bound has been proved.
                    row.iter().copied().map(map_impl).collect()
                } else {
                    cx.instantiate_sig(ty, row, &mut { map_impl }, &[], &[])
                };
            let Some(row) = instantiated else {
                return false;
            };
            vars.push(row);
            at += count;
        }
        if at != table.len() {
            return false;
        }
        let goal = ImplRegionGoal {
            predicate: flux_ty::Predicate {
                self_ty: alias.args[0],
                trait_ref: flux_ty::TraitRef {
                    trait_: alias.trait_,
                    name: alias.trait_name,
                    args: Ty::list(&alias.args[1..]),
                },
            },
            vars,
            lifetimes: Vec::new(),
            bound: Vec::new(),
        };
        let available = if index < selected.header_selection_count {
            &header_goals
        } else {
            &method_goals
        };
        if !cx.impl_prove_super(&goal, available, 0) {
            return false;
        }
    }
    cx.close_known();
    let solution = cx.solve(&Points::new(&body), &[], &[]);
    cx.errors.is_empty()
        && cx.check_universal(&solution).is_empty()
        && cx.check_type_tests(&solution).is_empty()
}

/// The normalized output of a concrete projection in a trait impl must
/// fulfill its written lifetime bound in the impl's declaration environment.
pub(crate) fn impl_projection_bounds_well_formed(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
) -> bool {
    let Some(block) = sigs.regions.impls.get(imp) else {
        return true;
    };
    if block.projection_bounds.is_empty() {
        return true;
    }
    let body = Body::empty(None);
    let none = Requirements::default();
    let mut cx = Cx::new(&body, items, sigs, &none);
    let Some((lifetimes, env)) = cx.impl_header_environment(imp) else {
        return false;
    };
    cx.projection_outlives.clear();
    for bound in &block.projection_bounds {
        // An equality assumed by this impl can also rewrite an abstract
        // projection. That does not make it a concrete header requirement.
        let selected = flux_solve::traits::normalize(items, sigs, &[], bound.ty);
        if !matches!(selected.kind(), TyKind::Alias(_))
            && !cx.prove_projection_bounds(
                std::slice::from_ref(bound),
                &lifetimes,
                &[],
                &[],
                &env,
                items.impls[imp].self_range,
            )
        {
            return false;
        }
    }
    let solution = cx.solve(&Points::new(&body), &[], &[]);
    cx.errors.is_empty()
        && cx.check_universal(&solution).is_empty()
        && cx.check_type_tests(&solution).is_empty()
}

/// Checks the supertraits at the declaration, even for an unused, empty
/// impl. Header lifetimes are universal: selecting a supertrait impl may
/// require relations, but may not add them to what the header guarantees.
pub(crate) fn impl_supertraits_match(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
) -> Option<bool> {
    impl_header_match(items, sigs, imp, false)
}

/// Associated-value bounds use the same universal header assumptions as
/// supertraits, but remain a separate set of declaration obligations.
pub(crate) fn impl_associated_bounds_match(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
) -> Option<bool> {
    impl_header_match(items, sigs, imp, true)
}

fn impl_header_match(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
    associated: bool,
) -> Option<bool> {
    let (Some(block), Some(&self_ty), Some(&trait_ref)) = (
        sigs.regions.impls.get(imp),
        sigs.impls.get(imp),
        sigs.impl_traits.get(imp),
    ) else {
        return Some(true);
    };
    if sigs.traits.get(trait_ref.trait_).is_none_or(|t| {
        if associated {
            t.type_bounds.is_empty()
        } else {
            t.supertraits.is_empty()
                && sigs
                    .trait_predicates
                    .get(trait_ref.trait_)
                    .is_none_or(|p| p.is_empty())
        }
    }) {
        return Some(true);
    }
    let body = Body::empty(None);
    let none = Requirements::default();
    let mut cx = Cx::new(&body, items, sigs, &none);
    *cx.normalization.projections_mut() = sigs
        .impl_projections
        .get(imp)
        .map_or(Vec::new(), |p| p.to_vec());
    *cx.normalization.memberships_mut() = sigs
        .impl_predicates
        .get(imp)
        .map_or(Vec::new(), |predicates| {
            flux_solve::traits::elaborate(sigs, predicates)
        });
    ranked_projections::extend_impl(items, sigs, imp, &mut cx.env_projection_equalities);
    cx.unsized_params = flux_solve::unsized_params(
        items,
        Some(flux_hir::Owner::Impl(imp)),
        &flux_hir::Generics::default(),
    );
    cx.header_type_equalities();
    cx.new_universal("'static".into());
    let lifetimes: Vec<_> = (0..block.names.len())
        .map(|i| cx.new_universal(format!("'{i}")))
        .collect();
    let map = |r| match r {
        Region::Static => Some(STATIC),
        Region::Param(i) => lifetimes.get(i as usize).copied(),
        Region::Erased | Region::Late(_) => None,
    };
    for p in block.outlives.iter() {
        match *p {
            Outlives::Region(a, b) => {
                let (Some(a), Some(b)) = (map(a), map(b)) else {
                    return None;
                };
                cx.known_pairs.push((a, b));
            }
            Outlives::Type(t, b) => {
                let b = map(b)?;
                cx.known_types.push((t, b));
            }
        }
    }
    cx.assume_projection_bounds(&block.projection_bounds, map);
    let written = sigs
        .impl_predicates
        .get(imp)
        .into_iter()
        .flatten()
        .copied()
        .enumerate()
        .map(|(index, predicate)| {
            (
                predicate,
                block.bound_selfs.get(index).cloned().unwrap_or_default(),
                block.bound_traits.get(index).cloned().unwrap_or_default(),
            )
        })
        .collect();
    let mut env = cx.original_region_goals(written, &lifetimes);
    // Projection instantiation in this declaration has no body owner from
    // which to recover assumptions. Retain only the original impl header.
    cx.family_goals = env.clone();

    let projections = cx.normalization.projections().to_vec();
    for (p, table) in projections.iter().zip(block.projections.iter()) {
        let callable =
            cx.is_fn_output(p.alias) && table.iter().any(|r| matches!(r, Region::Late(_)));
        if callable {
            let key = p.alias.map_args(|ty| cx.normalize(ty));
            if projections
                .iter()
                .filter(|other| other.alias.map_args(|ty| cx.normalize(ty)) == key)
                .take(2)
                .count()
                > 1
            {
                continue;
            }
        }
        let mut output_region = |r| match r {
            // The placeholder is replaced by the corresponding input row.
            Region::Late(_) if callable => Some(STATIC),
            _ => map(r),
        };
        if let Some(vars) = cx.instantiate_sig(p.ty, table, &mut output_region, &[], &[]) {
            if callable {
                cx.env_late.push((p.alias, table.clone()));
            }
            cx.env_regions.push((p.alias, vars));
        }
    }
    let vars = cx.instantiate_sig(self_ty, &block.self_ty, &mut { map }, &[], &[])?;
    let mut root = ImplRegionGoal {
        lifetimes: block
            .trait_lifetimes
            .iter()
            .map(|&r| map(r))
            .collect::<Option<_>>()?,
        predicate: trait_ref.with_self(self_ty),
        vars: vec![vars],
        bound: Vec::new(),
    };
    for (&ty, table) in trait_ref.args.iter().zip(block.trait_args.iter()) {
        let vars = cx.instantiate_sig(ty, table, &mut { map }, &[], &[])?;
        root.vars.push(vars);
    }
    let mut goals = Vec::new();
    let args: Vec<_> = std::iter::once(self_ty)
        .chain(trait_ref.args.iter().copied())
        .collect();
    let template_alias = |alias: AliasTy| {
        Ty::alias(AliasTy {
            args: Ty::list(
                &(0..alias.args.len())
                    .map(|i| Ty::param(i as u32, flux_intern::kw::SelfUpper))
                    .collect::<Vec<_>>(),
            ),
            ..alias
        })
    };
    // Definitions are substitutions, not the required equalities. Their
    // projection-selection well-formedness is a separate declaration check.
    for &(name, ref table) in &block.types {
        if !items.traits[trait_ref.trait_].generics.lifetimes.is_empty()
            || items.impls[imp].types.iter().any(|t| {
                t.name == name
                    && (!t.generics.lifetimes.is_empty() || !t.generics.params.is_empty())
            })
        {
            continue;
        }
        let value = flux_solve::traits::impl_type(sigs, imp, name)?;
        // Forward the declared bounds of an abstract output only after its
        // owner was found in the original impl header.
        if let TyKind::Alias(alias) = value.kind()
            && !flux_ty::regions::has_projection_inputs(items, alias)
            && cx.normalize(value) == value
            && let Some(owner) = cx
                .family_goals
                .iter()
                .find(|g| {
                    g.predicate.self_ty == alias.args[0]
                        && g.predicate.trait_ref.trait_ == alias.trait_
                        && g.predicate.trait_ref.args == &alias.args[1..]
                })
                .cloned()
        {
            cx.header_aliases.push(alias);
            let declaration = sigs.traits.get(alias.trait_)?;
            let bounds = declaration
                .type_bounds
                .iter()
                .filter(|(name, _)| *name == alias.name);
            let (_, regions) = sigs
                .regions
                .traits
                .get(alias.trait_)?
                .families
                .iter()
                .find(|(name, _)| *name == alias.name)?;
            if !bounds
                .map(|(_, bound)| bound)
                .eq(regions.output_traits.iter().map(|(bound, _)| bound))
            {
                return None;
            }
            let header = cx.family_goals.clone();
            for (bound, tables) in &regions.output_traits {
                let goal = cx.impl_region_goal_with_inputs(
                    bound.with_self(template_alias(alias)),
                    &[],
                    tables,
                    &owner.lifetimes,
                    alias.args,
                    &owner.vars,
                    None,
                    true,
                    Some(&header),
                    None,
                )?;
                if !cx.impl_super_goals_with_inputs(goal, &mut env, 0, Some(&header)) {
                    return None;
                }
            }
        }
        if !cx.impl_aliases_known(value, &[]) && !cx.impl_aliases_proven(value, &[], &env, 0) {
            let selections = block
                .type_selections
                .iter()
                .find(|(known, _)| *known == name)
                .map_or(&[][..], |(_, selections)| selections);
            if !cx.associated_value_selections(
                value,
                Some(table),
                selections,
                &lifetimes,
                &env,
                &mut FxHashMap::default(),
                0,
            ) {
                return None;
            }
        }
        let vars = cx.instantiate_sig(value, table, &mut { map }, &[], &[])?;
        if vars.len() != cx.slots(cx.normalize(value)) as usize {
            return None;
        }
        let alias = flux_solve::traits::alias_of(items, trait_ref, self_ty, name);
        cx.normalization
            .projections_mut()
            .push(flux_ty::Projection { alias, ty: value });
        cx.env_regions.push((alias, vars));
    }
    if associated {
        let sig = sigs.traits.get(trait_ref.trait_)?;
        for (index, &(name, bound)) in sig.type_bounds.iter().enumerate() {
            if !items.traits[trait_ref.trait_].generics.lifetimes.is_empty()
                || items.impls[imp].types.iter().any(|t| {
                    t.name == name
                        && (!t.generics.lifetimes.is_empty() || !t.generics.params.is_empty())
                })
            {
                continue;
            }
            let alias = flux_solve::traits::alias_of(items, trait_ref, self_ty, name);
            let occurrence = sig.type_bounds[..index]
                .iter()
                .filter(|(known, _)| *known == name)
                .count();
            let (stored, tables) = sigs
                .regions
                .traits
                .get(trait_ref.trait_)?
                .families
                .iter()
                .find(|(known, _)| *known == name)?
                .1
                .output_traits
                .get(occurrence)?;
            if *stored != bound {
                return None;
            }
            let goal = cx.impl_region_goal_with_inputs(
                bound.with_self(template_alias(alias)),
                &[],
                tables,
                &root.lifetimes,
                &args,
                &root.vars,
                None,
                false,
                Some(&env),
                None,
            )?;
            if !cx.impl_super_goals_with_inputs(goal, &mut goals, 0, Some(&env)) {
                return None;
            }
        }
        for goal in &goals {
            if !cx.impl_prove_super(goal, &env, 0) {
                return None;
            }
            if !cx.impl_super_equalities(goal, &env)? {
                return Some(false);
            }
        }
        if !cx.impl_equalities(&root, &env, true)? {
            return Some(false);
        }
    } else {
        if !cx.trait_parameters_hold(&root, &env, 0)? {
            return Some(false);
        }
        if !cx.impl_super_goals_with_inputs(root, &mut goals, 0, Some(&env)) {
            return None;
        }
        for goal in goals.iter().skip(1) {
            if !cx.impl_prove_super(goal, &env, 0) {
                return None;
            }
        }
        for goal in &goals {
            if !cx.impl_super_equalities(goal, &env)? {
                return Some(false);
            }
        }
    }
    cx.close_known();
    let solution = cx.solve(&Points::new(&body), &[], &[]);
    Some(
        cx.check_universal(&solution).is_empty()
            && cx.check_type_tests(&solution).is_empty()
            && cx.errors.is_empty(),
    )
}

/// The erased predicate and its separate region slots. Trait declarations
/// with lifetime parameters remain guarded by signature checking.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ImplRegionGoal {
    lifetimes: Vec<Var>,
    predicate: flux_ty::Predicate,
    vars: Vec<Vec<Var>>,
    /// Universally quantified callback inputs. An environment assumption may
    /// instantiate these; a required goal must hold for their arbitrary values.
    bound: Vec<Var>,
}

enum KnownOutlives {
    Static,
    Regions(FxHashSet<u32>),
}

struct Cx<'a> {
    body: &'a Body,
    items: &'a ItemTree,
    sigs: &'a Signatures,
    normalization: normalization::Environment,
    /// Abstract associated values whose owner is an original impl-header
    /// predicate. Only the associated-bound declaration check populates this.
    header_aliases: Vec<AliasTy>,
    family_depth: u32,
    ordinary_proven: Option<FxHashSet<ordinary::Key>>,
    family_goals: Vec<ImplRegionGoal>,
    /// Reference-implied facts keep the projection's exact selection inputs.
    projection_outlives: Vec<(Ty, Vec<Var>, Var)>,
    /// Original caller assumptions already reconstructed during projection re-entry.
    caller_goals_in_progress: Option<Vec<ImplRegionGoal>>,
    /// Declaration proof cycles are coinductive only across auto-trait goals
    /// with identical types and occurrence rows. Ordinary edges stay inductive.
    declaration_stack: Vec<(ImplRegionGoal, bool, bool)>,
    /// Answers live for one declaration proof and record its active hypotheses.
    declaration_memo: flux_solve::traits::CoinductiveMemo<(ImplRegionGoal, [usize; 17])>,
    /// The identity of the top-level assumption slice, which remains live
    /// until this proof finishes.
    declaration_env: (usize, usize),
    /// Advances on assumptions that the memo cannot represent.
    declaration_untracked: u32,
    declaration_family_goals: Vec<ImplRegionGoal>,
    declaration_call_projections: Vec<(flux_ty::Projection, Box<[Region]>)>,
    declaration_late_inputs: Vec<Var>,
    declaration_call: (TextRange, Category),
    unsized_params: Vec<bool>,
    slot_counts: FxHashMap<Ty, u32>,
    selected_source_signatures: FxHashMap<
        flux_hir::FunctionId,
        Option<std::rc::Rc<flux_ty::regions::SelectedMethodSignature>>,
    >,
    /// The first variable of each local's slots, and one past the last
    /// local's.
    local_base: Vec<Var>,
    vars: u32,
    /// The universal regions: their variables and names. `'static` is
    /// the first; then the function's lifetime parameters (a closure's
    /// one region for everything it is given); then any made for a
    /// parameter whose signature could not be matched.
    universal: Vec<(Var, String)>,
    /// The universal region each variable is, if any.
    universal_of: FxHashMap<Var, u32>,
    /// `'a: 'b` between universal regions, by index, as the bounds and
    /// signature say.
    known_pairs: Vec<(u32, u32)>,
    /// Transitive facts for sources with written edges. Reflexivity and the
    /// universal reach of `'static` are handled directly in `known`.
    known: FxHashMap<u32, KnownOutlives>,
    known_edges: Adjacency,
    caller_reachability: std::cell::RefCell<CallerReachability>,
    /// `T: 'a` the bounds and signature say, by universal index.
    known_types: Vec<(Ty, u32)>,
    param_set_type_outlives: Option<Vec<Outlives<Var>>>,
    /// The function's universal regions that its parameters' types
    /// name, by index.
    in_params: Vec<u32>,
    /// What the bounds in scope say associated types are, where they
    /// name lifetimes (`I: Iterator<Item = &'a T>`): their slots.
    env_regions: Vec<(AliasTy, Vec<Var>)>,
    /// The category of the constraints proving a bound makes: a call's
    /// argument's, or, for a copy's `Copy`, none in particular.
    proving: Category,
    constraints: Vec<Constraint>,
    /// `T: 'r`: what must hold of a parameter or associated type.
    type_tests: Vec<(Ty, Var, TextRange)>,
    /// An associated output may outlive its target through any of several
    /// independent bounds on the same projection occurrence.
    family_outlives_tests: Vec<(Vec<Var>, Var, TextRange)>,
    /// Each loan's region, in order.
    loan_vars: Vec<Var>,
    /// Constraints by their `sup`, built lazily for explaining errors.
    by_sup: std::cell::OnceCell<Adjacency>,
    /// In a closure's body, what each universal region is to its
    /// creator.
    closure_ext: Vec<Option<Ext>>,
    /// The requirements of the closures the body makes and calls.
    requirements: &'a Requirements,
    /// In a closure's body, what it requires of its creator.
    own_requirements: Vec<(Ext, Ext, TextRange)>,
    own_type_requirements: Vec<(Ty, Ext, TextRange)>,
    /// Errors found while making constraints.
    errors: Vec<Diagnostic>,
    /// In a function returning opaque types, the slots of their hidden
    /// types in its return value.
    hidden: Vec<HiddenSlots>,
    /// The variables made for lifetimes elided in bounds: in the
    /// parameters of a `Fn`-family bound, its own (higher-ranked).
    holes: rustc_hash::FxHashSet<Var>,
    /// Relations implied by well-formed higher-ranked input types,
    /// such as the object bound outliving the reference in `&dyn Tr`.
    hole_pairs: rustc_hash::FxHashSet<(Var, Var)>,
    /// Pointer callback proofs wait until output projections have added their
    /// links, so a higher-ranked input cannot escape through Output.
    pointer_checks: Vec<PointerCheck>,
    /// Closed proof slots must not act as ordinary inference slots in a
    /// later proof, even after removal from the active binder.
    retired_pointer_placeholders: FxHashSet<Var>,
    /// The slots of the inputs of the call whose bounds are being
    /// proven: what the callee may give a closure where its parameters'
    /// slots cannot be told.
    call_inputs: Vec<Var>,
    /// The closures whose `Fn`-family bounds the call being checked
    /// proved, and those whose `Output` it normalized: whose
    /// requirements of their parameters' and return value's lifetimes
    /// it related to its own.
    proven_closures: rustc_hash::FxHashSet<flux_ty::ClosureId>,
    output_closures: rustc_hash::FxHashSet<flux_ty::ClosureId>,
    /// Where the call being checked is.
    call_range: TextRange,
    /// What the function's own `Fn`-family bounds say their results are,
    /// where those have the bounds' own lifetimes (`F: Fn(&T) -> &U`):
    /// at each call, the argument's (`Region::Late`).
    env_late: Vec<(AliasTy, Box<[Region]>)>,
    env_projection_equalities: Vec<ranked_projections::ProjectionEquality>,
    /// The slots of the parameters of the `Fn`-family bound being
    /// proven, which its result's `Region::Late` lifetimes are.
    late_inputs: Vec<Var>,
    /// What the bounds of the call being checked say associated types
    /// are, with the tables of their slots.
    call_projections: Vec<(flux_ty::traits::Projection, Box<[Region]>)>,
}

/// What a lifetime a closure is given is, where a bound says what it is
/// called with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosureSlot {
    Var(Var),
    /// The bound's own lifetime (`&T` in `F: Fn(&T)`), a different one
    /// at each call: nothing else may outlive it, nor it anything else.
    HigherRanked(Var),
    /// Something the call is given, which flux cannot tell.
    Input,
    /// Related where the closure's `Output` is normalized.
    Ret,
    None,
}

/// The slots of an opaque type's hidden type in its function's return
/// value, and the universal regions it must outlive one of (those it
/// captures) or all of (its `+ 'a` bounds).
struct HiddenSlots {
    opaque: flux_ty::OpaqueTy,
    ty: Ty,
    vars: Vec<Var>,
    captures: Vec<Var>,
    outlives: Vec<Var>,
    range: TextRange,
    name: flux_intern::Symbol,
}

/// What matching an `impl` block's header binds: each of its lifetimes,
/// and each of its type parameters' slots.
#[derive(Clone)]
struct ImplBinding {
    lifetimes: Vec<Option<Var>>,
    types: Vec<Option<Vec<Var>>>,
}

impl<'a> Cx<'a> {
    fn new(
        body: &'a Body,
        items: &'a ItemTree,
        sigs: &'a Signatures,
        requirements: &'a Requirements,
    ) -> Cx<'a> {
        let env = match body.owner {
            Some(f) => flux_solve::traits::projections_of(items, sigs, f),
            None => Vec::new(),
        };
        let memberships = body.owner.map_or(Vec::new(), |f| {
            flux_solve::traits::elaborate(sigs, &flux_solve::traits::predicates_of(items, sigs, f))
        });
        Cx {
            body,
            items,
            sigs,
            normalization: normalization::Environment::new(env, memberships),
            header_aliases: Vec::new(),
            family_depth: 0,
            ordinary_proven: None,
            family_goals: Vec::new(),
            projection_outlives: Vec::new(),
            caller_goals_in_progress: None,
            declaration_stack: Vec::new(),
            declaration_memo: Default::default(),
            declaration_env: (0, 0),
            declaration_untracked: 0,
            declaration_family_goals: Vec::new(),
            declaration_call_projections: Vec::new(),
            declaration_late_inputs: Vec::new(),
            declaration_call: (TextRange::default(), Category::Boring),
            unsized_params: body.owner.map_or(Vec::new(), |f| {
                let function = &items.functions[f];
                flux_solve::unsized_params(items, function.owner, &function.generics)
            }),
            slot_counts: FxHashMap::default(),
            selected_source_signatures: FxHashMap::default(),
            local_base: Vec::new(),
            vars: 0,
            universal: Vec::new(),
            universal_of: FxHashMap::default(),
            known_pairs: Vec::new(),
            known: FxHashMap::default(),
            known_edges: Adjacency::default(),
            caller_reachability: Default::default(),
            known_types: Vec::new(),
            param_set_type_outlives: None,
            in_params: Vec::new(),
            env_regions: Vec::new(),
            proving: Category::CallArgument,
            constraints: Vec::new(),
            type_tests: Vec::new(),
            family_outlives_tests: Vec::new(),
            loan_vars: Vec::new(),
            by_sup: std::cell::OnceCell::new(),
            closure_ext: Vec::new(),
            requirements,
            own_requirements: Vec::new(),
            own_type_requirements: Vec::new(),
            errors: Vec::new(),
            hidden: Vec::new(),
            holes: Default::default(),
            hole_pairs: Default::default(),
            pointer_checks: Vec::new(),
            retired_pointer_placeholders: Default::default(),
            call_inputs: Vec::new(),
            proven_closures: Default::default(),
            output_closures: Default::default(),
            call_range: TextRange::default(),
            env_late: Vec::new(),
            env_projection_equalities: body.owner.map_or_else(Vec::new, |f| {
                ranked_projections::for_function(items, sigs, f)
            }),
            late_inputs: Vec::new(),
            call_projections: Vec::new(),
        }
    }

    fn slots(&mut self, ty: Ty) -> u32 {
        if let Some(&n) = self.slot_counts.get(&ty) {
            return n;
        }
        let n = flux_ty::regions::slots(self.items, ty) as u32;
        self.slot_counts.insert(ty, n);
        n
    }

    /// Actual generic arguments can introduce projections absent from the
    /// declaration. Allocate rows for their normalized value types, matching
    /// the input/output rows that instantiate_sig and relate_types consume.
    fn instantiated_type_vars(&mut self, args: &[Ty]) -> Vec<Vec<Var>> {
        args.iter()
            .map(|&ty| {
                let normalized = self.normalize(ty);
                let count = self.slots(normalized);
                self.fresh_list(count)
            })
            .collect()
    }

    fn item_type_rows(&mut self, args: &[Ty], mut vars: &[Var]) -> Option<Vec<Vec<Var>>> {
        let mut rows = Vec::with_capacity(args.len());
        for &arg in args {
            let slots = self.slots(arg);
            let normalized = self.normalize(arg);
            if normalized != arg && (slots != 0 || self.slots(normalized) != 0) {
                return None;
            }
            let (row, rest) = vars.split_at_checked(slots as usize)?;
            rows.push(row.to_vec());
            vars = rest;
        }
        vars.is_empty().then_some(rows)
    }

    fn fresh(&mut self) -> Var {
        self.vars += 1;
        self.vars - 1
    }

    fn fresh_list(&mut self, n: u32) -> Vec<Var> {
        (0..n).map(|_| self.fresh()).collect()
    }

    fn new_universal(&mut self, name: String) -> Var {
        let var = self.fresh();
        self.universal_of.insert(var, self.universal.len() as u32);
        self.universal.push((var, name));
        var
    }

    fn outlives(&mut self, sup: Var, sub: Var, category: Category, range: TextRange) {
        if sup != sub {
            self.constraints.push(Constraint {
                sup,
                sub,
                category,
                range,
            });
        }
    }

    fn equate(&mut self, a: Var, b: Var, category: Category, range: TextRange) {
        self.outlives(a, b, category, range);
        self.outlives(b, a, category, range);
    }

    /// Proof-only universals have no caller slot. Record the actual index
    /// so a temporary quantified proof cannot shift the closure's slots.
    fn record_closure_region(&mut self, var: Var, external: Ext) {
        let index = self.universal_of[&var] as usize;
        if self.closure_ext.len() <= index {
            self.closure_ext.resize(index + 1, None);
        }
        self.closure_ext[index] = Some(external);
    }

    fn closure_region(&self, index: u32) -> Option<Ext> {
        self.closure_ext.get(index as usize).copied().flatten()
    }

    fn local_vars(&self, local: Local) -> Slots {
        let i = local.index();
        (self.local_base[i]..self.local_base[i + 1]).collect()
    }

    fn normalize(&self, ty: Ty) -> Ty {
        self.normalization.normalize(self.items, self.sigs, ty)
    }

    /// Inline constants retain generic type parameters from their function.
    /// Their storage has no rows for the function's local lifetimes.
    fn inherit_static_parameter_bounds(&mut self, function: flux_hir::FunctionId) {
        if let Some(regions) = self.sigs.regions.fns.get(function) {
            self.known_types
                .extend(regions.outlives.iter().filter_map(|bound| match *bound {
                    Outlives::Type(ty, Region::Static) if matches!(ty.kind(), TyKind::Param(_)) => {
                        Some((ty, STATIC))
                    }
                    _ => None,
                }));
        }
        let bounds = flux_solve::traits::predicates_of(self.items, self.sigs, function);
        self.known_types.extend(
            flux_solve::traits::elaborate(self.sigs, &bounds)
                .into_iter()
                .filter(|p| matches!(p.self_ty.kind(), TyKind::Param(_)))
                .filter(|p| trait_requires_static_self(self.sigs, p.trait_ref.trait_))
                .map(|p| (p.self_ty, STATIC)),
        );
    }

    /// Associated equalities in scope for a function and its closures.
    fn declared_body_projections<'sig>(
        items: &ItemTree,
        sigs: &'sig Signatures,
        function: flux_hir::FunctionId,
        regions: &'sig flux_ty::regions::FnRegions,
    ) -> impl Iterator<Item = (flux_ty::traits::Projection, &'sig [Region])> + use<'sig> {
        let (owner_projections, owner_rows) = items.functions[function]
            .owner
            .and_then(flux_hir::Owner::as_impl)
            .and_then(|imp| {
                Some((
                    sigs.impl_projections.get(imp)?.as_ref(),
                    sigs.regions.impls.get(imp)?.projections.as_ref(),
                ))
            })
            .unwrap_or((&[], &[]));
        let own_projections = sigs.fn_projections.get(function).map_or(&[][..], |p| p);
        owner_projections
            .iter()
            .copied()
            .zip(owner_rows.iter().map(AsRef::as_ref))
            .chain(
                own_projections
                    .iter()
                    .copied()
                    .zip(regions.projections.iter().map(AsRef::as_ref)),
            )
    }

    /// The universal regions, then each local's slots, and the
    /// constraints that tie the parameters' and return value's slots to
    /// the signature's.
    fn universal_regions(&mut self) {
        let body = self.body;
        let sigs = self.sigs;
        let fn_regions = match (body.owner, &body.upvars) {
            (Some(f), None) => sigs.regions.fns.get(f),
            _ => None,
        };
        if let (Some(function), Some(regions)) = (body.owner, fn_regions) {
            let predicates = sigs
                .fn_predicates
                .get(function)
                .map_or(&[][..], |rows| rows);
            let bounds: Vec<_> = predicates
                .iter()
                .copied()
                .zip(regions.bound_selfs.iter())
                .zip(regions.bound_traits.iter())
                .map(|((predicate, own), rows)| (predicate, &**own, rows.clone()))
                .collect();
            self.callable_bound_inputs_unambiguous(function, &bounds, TextRange::default());
        }
        let constant_impl =
            body.constant_owner
                .and_then(|konst| match self.items.consts[konst].owner {
                    Some(flux_hir::Owner::Impl(imp)) => Some(imp),
                    _ => None,
                });
        let constant_lifetimes = if let Some(imp) = constant_impl {
            match self.impl_header_environment(imp) {
                Some((lifetimes, _)) => Some(lifetimes),
                None => {
                    self.errors.push(Diagnostic::new(
                        TextRange::default(),
                        "constant owner lifetime metadata is not represented",
                    ));
                    if self.universal.is_empty() {
                        self.new_universal("'static".into());
                    }
                    None
                }
            }
        } else {
            self.new_universal("'static".to_owned());
            None
        };
        let enclosing_regions = body.owner.and_then(|f| sigs.regions.fns.get(f));
        if body.upvars.is_some() {
            self.record_closure_region(STATIC, Ext::Static);
        }
        if let Some(r) = enclosing_regions {
            for (i, n) in r.names.iter().enumerate() {
                let name = match n.name {
                    Some(name) => name.to_string(),
                    None => format!("'{}", i + 1),
                };
                let var = self.new_universal(name);
                if body.upvars.is_some() {
                    self.record_closure_region(
                        var,
                        Ext::Parent(body.owner.expect("enclosing function"), i as u32),
                    );
                }
            }
        }
        if body.upvars.is_some()
            && let Some(regions) = enclosing_regions
        {
            let map = |region| match region {
                Region::Static => Some(STATIC),
                Region::Param(index) if (index as usize) < regions.names.len() => Some(1 + index),
                _ => None,
            };
            for &bound in &regions.outlives {
                if let Outlives::Type(ty, region) = bound
                    && let Some(target) = map(region)
                {
                    self.known_types.push((ty, target));
                }
            }
            self.assume_projection_bounds(&regions.projection_bounds, map);
        }
        if let Some(function) = body.owner
            && let Some(imp) = self.items.functions[function]
                .owner
                .and_then(flux_hir::Owner::as_impl)
            && let Some(block) = sigs.regions.impls.get(imp)
        {
            self.assume_projection_bounds(&block.projection_bounds, |region| match region {
                Region::Static => Some(STATIC),
                Region::Param(index) => Some(1 + index),
                Region::Erased | Region::Late(_) => None,
            });
        }
        // Locals.
        let mut base = Vec::with_capacity(body.locals.len() + 1);
        for decl in body.locals.values() {
            base.push(self.vars);
            let n = self.slots(decl.ty);
            self.vars += n;
        }
        base.push(self.vars);
        self.local_base = base;
        let range = TextRange::default();
        let mut signature: Vec<(Local, Option<Vec<Var>>)> = Vec::new();
        if let (Some(r), Some(f)) = (fn_regions, body.owner) {
            let map = |region: Region| match region {
                Region::Static => Some(STATIC),
                Region::Param(i) => Some(1 + i),
                // The argument's at each call (`Cx::late_output`).
                Region::Late(_) => Some(STATIC),
                Region::Erased => None,
            };
            for p in r.outlives.iter() {
                match *p {
                    Outlives::Region(a, b) => {
                        if let (Some(a), Some(b)) = (map(a), map(b)) {
                            self.known_pairs.push((a, b));
                        }
                    }
                    Outlives::Type(t, b) => {
                        if let Some(b) = map(b) {
                            self.known_types.push((t, b));
                        }
                    }
                }
            }
            let projection_bounds =
                flux_ty::regions::signature_projection_outlives(self.items, sigs, f);
            self.assume_projection_bounds(&r.projection_bounds, map);
            self.assume_projection_bounds(&projection_bounds, map);
            // Instantiating a selected family can prove caller bounds. Its
            // proof must see the original signature assumptions before any
            // family requirements are generated.
            self.close_known();
            for table in r.params.iter() {
                for &region in table.iter() {
                    if let Region::Param(i) = region
                        && !self.in_params.contains(&(1 + i))
                    {
                        self.in_params.push(1 + i);
                    }
                }
            }
            // What its bounds and its block's say associated types are.
            for (p, table) in Self::declared_body_projections(self.items, sigs, f, r) {
                if self
                    .env_projection_equalities
                    .iter()
                    .any(|scheme| scheme.alias == p.alias)
                {
                    continue;
                }
                if table.iter().any(|r| matches!(r, Region::Late(_))) && !self.is_fn_output(p.alias)
                {
                    self.errors.push(Diagnostic::new(
                        range,
                        "higher-ranked equality input metadata is unavailable",
                    ));
                    continue;
                }
                if table.is_empty() {
                    continue;
                }
                if table.iter().any(|r| matches!(r, Region::Late(_))) {
                    self.env_late.push((p.alias, table.into()));
                }
                let mut map_var = map;
                if let Some(vars) = self.instantiate_sig(p.ty, table, &mut map_var, &[], &[]) {
                    self.env_regions.push((p.alias, vars));
                }
            }
            // A signature can require an impl's associated output to outlive
            // the borrow and then forward to another impl's output. Keep the
            // same requirement on the resolved projection with its own row.
            for occurrence in &projection_bounds {
                let resolved = self.normalize(occurrence.ty);
                if resolved == occurrence.ty
                    || !matches!(resolved.kind(), TyKind::Alias(alias)
                        if flux_ty::regions::has_projection_inputs(self.items, alias))
                {
                    continue;
                }
                if let Some(target) = map(occurrence.target)
                    && let Some(row) = self.instantiate_sig(
                        occurrence.ty,
                        &occurrence.regions,
                        &mut { map },
                        &[],
                        &[],
                    )
                    && row.len() == self.slots(resolved) as usize
                {
                    self.projection_outlives.push((resolved, row, target));
                }
            }
            let sig = &sigs.fns[f];
            let Ok(selected) = self.selected_source_signature(f, range) else {
                return;
            };
            let mut map_var = map;
            for (i, (&declared, regions)) in sig.params.iter().zip(r.params.iter()).enumerate() {
                let (ty, regions) = selected
                    .as_ref()
                    .map_or((declared, &**regions), |selected| {
                        (selected.params[i].ty, &*selected.params[i].regions)
                    });
                let local = Local::from_raw(i as u32 + 1);
                let vars = self.instantiate_sig(ty, regions, &mut map_var, &[], &[]);
                let vars = if selected.is_some() {
                    let vars = self.selected_local_shape(ty, vars, local, range);
                    if vars.is_none() {
                        return;
                    }
                    vars
                } else {
                    vars
                };
                let expanded = self.normalize(ty);
                if let Some(vars) = &vars {
                    self.assume_param_set_bounds(expanded, vars, range);
                }
                if expanded != declared
                    && let Some(vars) = &vars
                    && vars.len() == self.slots(expanded) as usize
                    && vars.iter().all(|var| self.universal_of.contains_key(var))
                {
                    // The caller supplies a well-formed parameter. A selected
                    // associated value can expose references the declared type
                    // could not contribute when its signature was resolved.
                    let mut implied = Vec::new();
                    flux_ty::regions::implied_outlives(
                        self.items,
                        sigs,
                        expanded,
                        vars,
                        &mut implied,
                    );
                    for fact in implied {
                        match fact {
                            Outlives::Region(a, b) => self.known_pairs.push((a, b)),
                            Outlives::Type(ty, region) => self.known_types.push((ty, region)),
                        }
                    }
                }
                signature.push((local, vars));
            }
            let vars = if r.opaques.is_empty() {
                let (ty, regions) = selected.as_ref().map_or((sig.ret, &*r.ret), |selected| {
                    (selected.ret.ty, &*selected.ret.regions)
                });
                let vars = self.instantiate_sig(ty, regions, &mut map_var, &[], &[]);
                if selected.is_some() {
                    let vars = self.selected_local_shape(ty, vars, Body::RETURN, range);
                    if vars.is_none() {
                        return;
                    }
                    vars
                } else {
                    vars
                }
            } else {
                let hidden = body.locals[Body::RETURN].ty;
                let mut out = Vec::new();
                self.reveal_sig(f, sig.ret, hidden, &r.ret, &mut 0, &mut out)
                    .then_some(out)
            };
            signature.push((Body::RETURN, vars));
        } else if body.owner.is_none() && body.upvars.is_none() {
            if let Some(konst) = body.constant_owner {
                let lifetimes = constant_lifetimes.as_deref().unwrap_or(&[]);
                if let Some(imp) = constant_impl {
                    self.check_impl_const_regions(konst, imp, lifetimes);
                }
                let mut map = |r| match r {
                    Region::Static => Some(STATIC),
                    Region::Param(i) => lifetimes.get(i as usize).copied(),
                    _ => None,
                };
                let vars = sigs.regions.consts.get(konst).and_then(|row| {
                    self.instantiate_sig(sigs.consts[konst], row, &mut map, &[], &[])
                });
                signature.push((Body::RETURN, vars));
            } else {
                let n = self.local_vars(Body::RETURN).len();
                signature.push((Body::RETURN, Some(vec![STATIC; n])));
            }
        } else if let Some(upvars) = &body.upvars {
            // Parent slots are already universal before inherited projection
            // rows are instantiated. Capture/argument relations are added below.
            self.close_known();
            // A closure: each lifetime of what it is given is universal,
            // and how they must relate is its creator's to check.
            let by_ref = upvars.kind != flux_ty::ClosureKind::FnOnce;
            // The creator's associated equalities can name parent lifetimes,
            // such as `I: Iterator<Item = &'a T>`. Keep those rows so a
            // closure calling `next` does not tie its output to the capture's
            // temporary mutable borrow.
            if let Some(f) = body.owner
                && let Some(r) = sigs.regions.fns.get(f)
            {
                for (p, table) in Self::declared_body_projections(self.items, sigs, f, r) {
                    let late = table.iter().any(|r| matches!(r, Region::Late(_)));
                    if table.is_empty() || (late && !self.is_fn_output(p.alias)) {
                        continue;
                    }
                    let mut map = |region| match region {
                        Region::Static | Region::Late(_) => Some(STATIC),
                        Region::Param(index) if (index as usize) < r.names.len() => Some(1 + index),
                        _ => None,
                    };
                    if let Some(vars) = self.instantiate_sig(p.ty, table, &mut map, &[], &[]) {
                        self.env_regions.push((p.alias, vars));
                        if late {
                            self.env_late.push((p.alias, table.into()));
                        }
                    }
                }
            }
            for i in 0..=body.param_count as u32 {
                let local = Local::from_raw(i);
                for (k, v) in self.local_vars(local).into_iter().enumerate() {
                    let k = k as u32;
                    let ext = match i {
                        0 => Ext::Ret(k),
                        1 if by_ref && k == 0 => Ext::SelfRef,
                        1 if by_ref => Ext::Upvar(k - 1),
                        1 => Ext::Upvar(k),
                        _ => Ext::Arg(k),
                    };
                    self.universal_of.insert(v, self.universal.len() as u32);
                    self.universal
                        .push((v, format!("'{}", self.universal.len())));
                    self.record_closure_region(v, ext);
                }
                // What their types imply is known.
                let ty = body.locals[local].ty;
                let vars = self.local_vars(local);
                if i != 0 && !vars.is_empty() {
                    // Captures and inputs are well formed on entry. Preserve
                    // the exact projection rows of their implied bounds.
                    let regions: Vec<_> = vars.iter().copied().map(Region::Param).collect();
                    let implied =
                        flux_ty::regions::type_projection_outlives(self.items, sigs, ty, &regions);
                    self.assume_projection_bounds(&implied, |region| match region {
                        Region::Static => Some(STATIC),
                        Region::Param(var) => Some(var),
                        Region::Erased | Region::Late(_) => None,
                    });
                }
                let mut implied = Vec::new();
                flux_ty::regions::implied_outlives_with_static(
                    self.items,
                    sigs,
                    ty,
                    &vars,
                    (i != 0).then_some(STATIC),
                    &mut implied,
                );
                for p in implied {
                    match p {
                        Outlives::Region(a, b) => self.known_pairs.push((a, b)),
                        // Input/environment references are given well formed.
                        // An inferred return value still owes its own proof.
                        Outlives::Type(ty, region) if i != 0 => self.known_types.push((ty, region)),
                        _ => {}
                    }
                }
            }
        }
        let mut adt_obligations = Vec::new();
        for (local, sig_vars) in signature {
            let vars = self.local_vars(local);
            adt_obligations.push((body.locals[local].ty, vars.clone(), range));
            match sig_vars {
                Some(sig_vars) if sig_vars.len() == vars.len() => {
                    for (&v, &s) in vars.iter().zip(&sig_vars) {
                        self.equate(v, s, Category::Boring, range);
                    }
                }
                _ => {
                    // A signature flux could not match to the body's
                    // types: lifetimes of their own, which nothing is
                    // known to outlive.
                    for v in vars {
                        let name = format!("'{}", self.universal.len());
                        let u = self.new_universal(name);
                        self.equate(v, u, Category::Boring, range);
                    }
                }
            }
        }
        // Unrepresented signature rows and closure parameters may have added
        // universals. Close only their declared/implied assumptions before
        // local annotations or relations can select another family.
        self.close_known();
        // A written local annotation constrains every assignment to its
        // bindings, even if the binding is unused or initialized on a branch.
        for (local, table, range) in &body.region_annotations {
            let vars = self.local_vars(*local);
            for (&v, r) in vars.iter().zip(table.iter()) {
                let fixed = match *r {
                    Region::Static => Some(STATIC),
                    Region::Param(i) => enclosing_regions
                        .and_then(|r| r.names.get(i as usize))
                        .map(|_| 1 + i)
                        .or_else(|| {
                            constant_lifetimes
                                .as_ref()
                                .and_then(|rows| rows.get(i as usize).copied())
                        }),
                    _ => None,
                };
                if let Some(fixed) = fixed {
                    self.equate(v, fixed, Category::Assignment, *range);
                }
            }
            let ty = body.locals[*local].ty;
            adt_obligations.push((ty, vars.clone(), *range));
            self.require_written_type_wf(ty, &vars, Category::Assignment, *range);
        }
        for (source, dest, variance, range) in &body.region_relations {
            let (source, from) = self.place_regions(source);
            let (ty, to) = self.place_regions(dest);
            self.relate_types(
                source,
                &from,
                ty,
                &to,
                *variance,
                Category::Assignment,
                *range,
            );
        }
        self.close_known();
        for (ty, vars, range) in adt_obligations {
            self.adt_obligations(ty, &vars, range);
        }
    }

    /// `known` from `known_pairs`: reflexive, with `'static` outliving
    /// everything, and transitive.
    fn close_known(&mut self) {
        let n = self.universal.len();
        let known_edges = Adjacency::new(
            n,
            self.known_pairs.iter().filter_map(|&(a, b)| {
                let a = self.universal_of[&a];
                let b = self.universal_of[&b];
                (a != 0 && a != b).then_some((a, b))
            }),
        );
        // The adjacency includes the universal count and their indexed edges.
        // Repeated proof queries can close the same relation many times.
        if self.known_edges == known_edges {
            return;
        }
        self.caller_reachability.get_mut().baseline = None;
        self.known_edges = known_edges;
        self.known.clear();
        let mut pending = Vec::new();
        for source in 1..n {
            let edges = &self.known_edges[source];
            if edges.is_empty() {
                continue;
            }
            pending.extend_from_slice(edges);
            let mut reachable = FxHashSet::default();
            let mut reaches_static = false;
            while let Some(target) = pending.pop() {
                if target == 0 {
                    reaches_static = true;
                    pending.clear();
                    break;
                }
                if target as usize != source && reachable.insert(target) {
                    pending.extend_from_slice(&self.known_edges[target as usize]);
                }
            }
            self.known.insert(
                source as u32,
                if reaches_static {
                    KnownOutlives::Static
                } else {
                    KnownOutlives::Regions(reachable)
                },
            );
        }
    }

    /// The slots of an instance of `ty`, a type in a signature's terms
    /// whose own slots are `own`, with `map` giving each of those and
    /// `args`, of slots `arg_vars`, its generic arguments: `None` if it
    /// cannot be matched to the instance's type (an associated type no
    /// `impl` block decides).
    fn instantiate_sig(
        &mut self,
        ty: Ty,
        own: &[Region],
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        let mut out = Vec::new();
        let mut next = 0;
        self.inst(ty, own, &mut next, map, args, arg_vars, &mut out)
            .then_some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn inst<A: AsRef<[Var]>, O: Extend<Var>>(
        &mut self,
        ty: Ty,
        own: &[Region],
        next: &mut usize,
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[A],
        out: &mut O,
    ) -> bool {
        let mut own_slot = |next: &mut usize, out: &mut O| -> bool {
            let r = own.get(*next).copied().unwrap_or(Region::Erased);
            *next += 1;
            match map(r) {
                Some(v) => {
                    out.extend([v]);
                    true
                }
                None => false,
            }
        };
        match ty.kind() {
            TyKind::Param(p) => {
                if let Some(vars) = arg_vars.get(p.index as usize) {
                    out.extend(vars.as_ref().iter().copied());
                }
                true
            }
            TyKind::Ref(_, t) => {
                own_slot(next, out) && self.inst(t, own, next, map, args, arg_vars, out)
            }
            TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.inst(t, own, next, map, args, arg_vars, out)
            }
            TyKind::Tuple(list) => list
                .iter()
                .all(|&t| self.inst(t, own, next, map, args, arg_vars, out)),
            TyKind::Adt(adt, list) => {
                let n = self.items.structs[adt.strukt].generics.lifetimes.len();
                (0..n).all(|_| own_slot(next, out))
                    && list
                        .iter()
                        .all(|&t| self.inst(t, own, next, map, args, arg_vars, out))
            }
            TyKind::Closure(_, list) => {
                let upvars = flux_ty::ClosureArgs::split(list).upvars;
                self.inst(upvars, own, next, map, args, arg_vars, out)
            }
            TyKind::Opaque(opaque) => {
                (0..opaque.lifetimes).all(|_| own_slot(next, out))
                    && opaque
                        .args
                        .iter()
                        .all(|&t| self.inst(t, own, next, map, args, arg_vars, out))
            }
            TyKind::Dynamic(object) => {
                (0..flux_ty::regions::object_own_slots(self.items, object))
                    .all(|_| own_slot(next, out))
                    && flux_ty::regions::object_region_types(self.items, object)
                        .all(|ty| self.inst(ty, own, next, map, args, arg_vars, out))
            }
            TyKind::FnPtr(sig) => {
                let Some(r) = sig.regions else {
                    return true;
                };
                for _ in 0..r.free {
                    if !own_slot(next, out) {
                        return false;
                    }
                }
                r.types
                    .iter()
                    .all(|&t| self.inst(t, own, next, map, args, arg_vars, out))
            }
            TyKind::Alias(alias) if flux_ty::regions::has_projection_inputs(self.items, alias) => {
                match self.instantiate_family(alias, own, next, map, args, arg_vars) {
                    Some(vars) => {
                        out.extend(vars);
                        true
                    }
                    None => false,
                }
            }
            TyKind::Alias(alias) => {
                let instance = if args.is_empty() { ty } else { ty.subst(args) };
                let normalized = self.normalize(instance);
                if self.slots(normalized) == 0 {
                    return true;
                }
                // A bound's result with its own lifetimes is the call's
                // arguments', below.
                if let TyKind::Alias(a) = instance.kind()
                    && !self.env_late.iter().any(|(e, _)| *e == a)
                    && let Some((_, vars)) = self.env_regions.iter().find(|(e, _)| *e == a)
                {
                    out.extend(vars.iter().copied());
                    return true;
                }
                // Each argument's slots, which are its parameters'.
                let mut alias_vars = Vec::new();
                for &a in alias.args {
                    let mut vars = Vec::new();
                    let mut none = |_| None;
                    if !self.inst(a, &[], &mut 0, &mut none, args, arg_vars, &mut vars) {
                        return false;
                    }
                    alias_vars.push(vars);
                }
                let TyKind::Alias(instance) = instance.kind() else {
                    return false;
                };
                // Substitution can introduce captured inputs into a legacy
                // parameter-only alias, such as Iterator::Item for an abstract
                // IntoIterator::IntoIter. Its substituted occurrence uses the
                // same projection path as an explicitly written reference.
                let output = if flux_ty::regions::has_projection_inputs(self.items, instance) {
                    self.ordinary_projection_output(instance, &[], &alias_vars)
                } else {
                    self.normalize_regions(instance, &alias_vars, 0)
                };
                match output {
                    Some(vars) => {
                        out.extend(vars);
                        true
                    }
                    None => false,
                }
            }
            _ => true,
        }
    }

    /// The slots of the type `alias`, whose arguments' slots are
    /// `arg_vars`, normalizes to through the `impl` block for it.
    fn normalize_regions(
        &mut self,
        alias: AliasTy,
        arg_vars: &[Vec<Var>],
        depth: u32,
    ) -> Option<Vec<Var>> {
        if let Some(scheme) = self.caller_projection_equality(alias).ok()? {
            return self.projection_equality_output(&scheme, &[], arg_vars, &[]);
        }
        if depth > DECLARATION_RECURSION_LIMIT {
            return None;
        }
        if let Some((_, vars)) = self.env_regions.iter().find(|(e, _)| *e == alias) {
            let mut vars = vars.clone();
            // A bound's result with its own lifetimes: the argument's.
            if let Some((_, table)) = self.env_late.iter().find(|(e, _)| *e == alias)
                && table.len() == vars.len()
            {
                let inputs = arg_vars.get(1).map_or(&[][..], Vec::as_slice);
                for (v, r) in vars.iter_mut().zip(table.iter()) {
                    if let Region::Late(j) = *r
                        && let Some(&input) = inputs.get(j as usize)
                    {
                        *v = input;
                    }
                }
            }
            return Some(vars);
        }
        if let TyKind::Dynamic(object) = alias.args[0].kind()
            && self.is_fn_output(alias)
            && let Some(sig) = self.stored_callable_object_signature(object)
        {
            // The object's lifetime bound comes before its signature's.
            return self.signature_output(
                sig,
                arg_vars.first()?.get(1..)?,
                alias,
                arg_vars.get(1)?,
            );
        }
        if let TyKind::Dynamic(object) = alias.args[0].kind()
            && let Some(projection) =
                flux_solve::traits::dyn_projections(self.items, self.sigs, alias.args[0], object)
                    .into_iter()
                    .find(|projection| projection.alias == alias)
        {
            if arg_vars.first()?.len() != self.slots(alias.args[0]) as usize {
                return None;
            }
            let row = flux_ty::regions::object_associated_range(
                self.items,
                object,
                projection.alias.trait_,
                projection.alias.name,
            )?;
            return arg_vars.first()?.get(row).map(<[Var]>::to_vec);
        }
        if let Some(output) = self.family_projection_output(alias, arg_vars, &[], &[]) {
            return Some(output);
        }
        // An associated type's declaration can forward another projection:
        // IntoIterator::IntoIter: Iterator<Item = Self::Item>. Preserve the
        // caller's Item regions through that equality instead of tying them
        // to the temporary reference used to call Iterator::next.
        if let TyKind::Alias(owner) = alias.args[0].kind() {
            let implied: Vec<_> = self
                .sigs
                .traits
                .get(owner.trait_)
                .into_iter()
                .flat_map(|sig| sig.implied.iter())
                .map(|p| p.subst(owner.args))
                .filter(|p| p.alias == alias)
                .collect();
            let mut forwarded = None;
            for projection in implied {
                if let TyKind::Alias(source) = projection.ty.kind()
                    && source != alias
                    && !self.env_late.iter().any(|(e, _)| *e == source)
                    && let Some((_, vars)) = self.env_regions.iter().find(|(e, _)| *e == source)
                {
                    if forwarded.as_ref().is_some_and(|previous| previous != vars) {
                        return None;
                    }
                    forwarded = Some(vars.clone());
                }
            }
            if forwarded.is_some() {
                return forwarded;
            }
        }
        if alias.owner_lifetimes == 0
            && arg_vars.len() == alias.args.len()
            && arg_vars.iter().all(Vec::is_empty)
            && alias.args.iter().all(|&arg| self.slots(arg) == 0)
            && self
                .normalization
                .projections()
                .iter()
                .any(|projection| projection.alias == alias)
            && let Some(row) = self.inherited_projection_output(alias)
        {
            return Some(row);
        }
        // What an opaque type's bounds say, or else what an `impl`
        // block for it does (`impl<I: Iterator> IntoIterator for I`).
        if let TyKind::Opaque(opaque) = alias.args[0].kind()
            && let Some(vars) = self.opaque_projection(
                opaque,
                alias,
                arg_vars.first()?,
                arg_vars.get(1).map_or(&[][..], Vec::as_slice),
            )
        {
            return Some(vars);
        }
        if let Some(row) = self.opaque_inherited_output(alias, arg_vars) {
            return Some(row);
        }
        if let TyKind::Closure(id, list) = alias.args[0].kind()
            && self.is_fn_output(alias)
        {
            let inputs = arg_vars.get(1).map_or(&[][..], Vec::as_slice);
            return Some(self.closure_output(id, list, arg_vars.first()?, inputs));
        }
        if self.is_fn_output(alias) {
            let inputs = arg_vars.get(1)?;
            if let TyKind::FnDef(_) = alias.args[0].kind() {
                let callee = alias.args[0];
                return self.function_output(callee, inputs, arg_vars.first()?);
            }
            if let TyKind::FnPtr(sig) = alias.args[0].kind() {
                if sig.regions.is_some() {
                    return self.signature_output(sig, arg_vars.first()?, alias, inputs);
                }
                if self.slots(sig.ret()) != 0 {
                    return None;
                }
                return Some(Vec::new());
            }
        }
        // Recursive instantiation above produced the rows of the selected
        // argument values. Match those rows against their normalized types,
        // rather than a nested projection's zero-slot declaration spelling.
        let inputs: Vec<_> = alias.args.iter().map(|&ty| self.normalize(ty)).collect();
        if inputs.len() != arg_vars.len()
            || inputs
                .iter()
                .zip(arg_vars)
                .any(|(&ty, row)| row.len() != self.slots(ty) as usize)
        {
            return None;
        }
        let (items, sigs) = (self.items, self.sigs);
        let goal = flux_ty::Predicate {
            self_ty: inputs[0],
            trait_ref: flux_ty::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: Ty::list(&inputs[1..]),
            },
        };
        let selected = match flux_solve::traits::select_impl(items, sigs, goal) {
            Some(selected) => Some(selected),
            None => {
                // A rigid caller parameter can select a blanket impl only
                // through its original caller bounds. Header matching alone
                // does not establish the selected impl's conditions.
                let candidate = self.matching_impl(goal)?;
                let known = if self.body.owner.is_none() {
                    self.family_goals.clone()
                } else {
                    self.caller_region_goals()
                };
                let requirement = ImplRegionGoal {
                    predicate: goal,
                    vars: arg_vars.to_vec(),
                    lifetimes: Vec::new(),
                    bound: Vec::new(),
                };
                if !self.impl_prove_super(&requirement, &known, depth) {
                    return None;
                }
                Some(candidate)
            }
        };
        if let Some((imp, impl_args)) = selected {
            let value = flux_solve::traits::impl_type(sigs, imp, alias.name)?;
            let regions = sigs.regions.impls.get(imp)?;
            let projection_env = regions
                .header_selections
                .iter()
                .any(|selections| !selections.is_empty())
                .then(|| {
                    if self.body.owner.is_some() {
                        self.caller_region_goals()
                    } else {
                        self.family_goals.clone()
                    }
                });
            let ImplBinding { lifetimes, types } = self.bind_impl(
                imp,
                &impl_args,
                &inputs,
                arg_vars,
                &[],
                TextRange::default(),
                depth,
                projection_env.as_deref(),
            )?;
            let mut type_vars = Vec::with_capacity(types.len());
            for (j, t) in types.into_iter().enumerate() {
                match t {
                    Some(vars) => type_vars.push(vars),
                    None if self.slots(impl_args[j]) == 0 => type_vars.push(Vec::new()),
                    None => return None,
                }
            }
            let table = regions
                .types
                .iter()
                .find(|(n, _)| *n == alias.name)?
                .1
                .clone();
            let mut map = |r: Region| match r {
                Region::Static => Some(STATIC),
                Region::Param(i) => lifetimes.get(i as usize).copied().flatten(),
                Region::Erased | Region::Late(_) => None,
            };
            return self.instantiate_sig(value, &table, &mut map, &impl_args, &type_vars);
        }
        None
    }

    /// The slots of `alias`, the `Output` of a callable value of signature
    /// `sig` whose free slots are `own`, called with inputs of slots `inputs`.
    fn signature_output(
        &mut self,
        sig: flux_ty::FnSigTy,
        own: &[Var],
        alias: AliasTy,
        inputs: &[Var],
    ) -> Option<Vec<Var>> {
        let input = self.normalize(*alias.args.get(1)?);
        let TyKind::Tuple(types) = input.kind() else {
            return None;
        };
        let mut at = 0;
        let mut rows = Vec::new();
        for &ty in types {
            let n = self.slots(ty) as usize;
            rows.push(inputs.get(at..at + n)?.to_vec());
            at += n;
        }
        self.pointer_inputs(sig, own, types, &rows, self.call_range)
    }

    fn inherited_projection_output(&mut self, alias: AliasTy) -> Option<Vec<Var>> {
        let alias_ty = Ty::alias(alias);
        if self.caller_goals_in_progress.is_some() || self.family_depth >= 16 {
            return None;
        }
        let expected = self.normalize(alias_ty);
        if expected == alias_ty || expected.has_error() {
            return None;
        }
        self.family_depth += 1;
        let goals = self.caller_region_goals();
        let result = self.inherited_projection_from_goals(alias, expected, &goals);
        self.family_depth -= 1;
        result
    }

    fn inherited_projection_from_goals(
        &mut self,
        alias: AliasTy,
        expected: Ty,
        goals: &[ImplRegionGoal],
    ) -> Option<Vec<Var>> {
        let mut found = None;
        for goal in goals {
            let owner = goal.predicate.trait_ref.trait_;
            let Some(declaration) = self.sigs.traits.get(owner) else {
                continue;
            };
            if !goal.bound.is_empty() || declaration.header_projections.is_empty() {
                continue;
            }
            let args: Vec<_> = std::iter::once(goal.predicate.self_ty)
                .chain(goal.predicate.trait_ref.args.iter().copied())
                .collect();
            let self_param = Ty::param(0, flux_intern::kw::SelfUpper);
            let mut equalities = declaration
                .header_projections
                .iter()
                .enumerate()
                .filter(|(_, projection)| {
                    projection.alias.self_ty() == self_param
                        && Ty::alias(projection.alias).subst(&args) == Ty::alias(alias)
                })
                .peekable();
            if equalities.peek().is_none() {
                continue;
            }
            let (_, _, tables) =
                flux_ty::regions::trait_bound_regions(self.items, self.sigs, owner)?;
            for (i, projection) in equalities {
                let mut map = |r| match r {
                    Region::Static => Some(STATIC),
                    Region::Param(i) => goal.lifetimes.get(i as usize).copied(),
                    _ => None,
                };
                if self.normalize(projection.ty.subst(&args)) != expected {
                    return None;
                }
                let row = self.instantiate_sig(
                    projection.ty,
                    tables.get(i)?,
                    &mut map,
                    &args,
                    &goal.vars,
                )?;
                if row.len() != self.slots(expected) as usize
                    || found.as_ref().is_some_and(|old| old != &row)
                {
                    return None;
                }
                found = Some(row);
            }
        }
        found
    }

    /// A function item's output, instantiated from the same signature as
    /// a direct call. It may borrow its arguments, never an adapter that
    /// stores it; invariant slots must stay equal to the inputs' slots.
    fn function_output(&mut self, ty: Ty, inputs: &[Var], item: &[Var]) -> Option<Vec<Var>> {
        let TyKind::FnDef(def) = ty.kind() else {
            return None;
        };
        self.function_output_with_obligations(
            ty,
            def.sig.params(),
            inputs,
            FunctionUse::Call,
            None,
            ItemRegions::Stored(item),
        )
    }

    fn function_output_typed(
        &mut self,
        ty: Ty,
        input_types: &[Ty],
        inputs: &[Var],
    ) -> Option<Vec<Var>> {
        self.function_output_with_obligations(
            ty,
            input_types,
            inputs,
            FunctionUse::Call,
            None,
            ItemRegions::Owner(&[]),
        )
    }

    /// Instantiate the item's bounds even when its address exposes no callable
    /// region recipe. Type arguments absent from the ABI still constrain it.
    fn item_instantiation(
        &mut self,
        function: flux_hir::FunctionId,
        args: &[Ty],
        written: Option<&flux_ty::regions::TypeArgRegions>,
        use_: FunctionUse,
        range: TextRange,
        item_regions: ItemRegions<'_>,
    ) -> Option<(Vec<Var>, Vec<Vec<Var>>)> {
        let regions = self.sigs.regions.fns.get(function)?;
        if let Some(flux_hir::Owner::Trait(owner)) = self.items.functions[function].owner
            && regions.owner as usize != self.items.traits[owner].generics.lifetimes.len()
        {
            self.missing_trait_owner_regions(function, range);
            return None;
        }
        let (lifetimes, type_vars) = match item_regions {
            ItemRegions::Stored(row) => self.stored_item_inputs(function, args, row)?,
            ItemRegions::Owner(owner) => {
                let remaining = regions.names.len().checked_sub(owner.len())?;
                let mut lifetimes = owner.to_vec();
                lifetimes.extend(self.fresh_list(remaining as u32));
                (lifetimes, self.instantiated_type_vars(args))
            }
        };
        if let Some(written) = written {
            for (index, row) in written {
                if *index == flux_ty::regions::IMPL_SELF_ARG {
                    let mut map = |r| match r {
                        Region::Static => Some(STATIC),
                        Region::Param(i) => lifetimes.get(i as usize).copied(),
                        Region::Erased | Region::Late(_) => None,
                    };
                    self.impl_self_annotation(function, row, &mut map, args, &type_vars, range);
                    continue;
                }
                // A qualified trait path can fix the owner's lifetimes even
                // when none of its type arguments has a region slot.
                let vars = if *index == flux_ty::regions::TRAIT_LIFETIMES_ARG {
                    lifetimes.get(..regions.owner as usize)?
                } else {
                    type_vars.get(*index as usize)?
                };
                if vars.len() != row.len() {
                    return None;
                }
                for (&var, region) in vars.iter().zip(row.iter()) {
                    let declared = match *region {
                        Region::Static => Some(STATIC),
                        Region::Param(i) if self.universal_of.contains_key(&(1 + i)) => Some(1 + i),
                        Region::Erased => None,
                        Region::Param(_) | Region::Late(_) => return None,
                    };
                    if let Some(declared) = declared {
                        self.equate(var, declared, Category::CallArgument, range);
                    }
                }
            }
        }
        // Enforce the owner contract even if a malformed input/output table
        // makes normalization fall back before it can produce output slots.
        self.signature_obligations_for(function, &lifetimes, args, &type_vars, range, use_);
        Some((lifetimes, type_vars))
    }

    fn stored_item_inputs(
        &mut self,
        function: flux_hir::FunctionId,
        args: &[Ty],
        row: &[Var],
    ) -> Option<(Vec<Var>, Vec<Vec<Var>>)> {
        let regions = self.sigs.regions.fns.get(function)?;
        let owner =
            flux_ty::regions::function_item_owner_lifetimes(self.items, self.sigs, function);
        let early = flux_ty::regions::method_early_lifetimes(self.items, self.sigs, function)
            .unwrap_or_default();
        let (captured, type_row) = row.split_at_checked(owner as usize + early.len())?;
        let mut lifetimes = self.fresh_list(regions.names.len() as u32);
        for (index, &var) in (0..owner).chain(early).zip(captured) {
            *lifetimes.get_mut(index as usize)? = var;
        }
        Some((lifetimes, self.item_type_rows(args, type_row)?))
    }

    fn function_output_with_obligations(
        &mut self,
        ty: Ty,
        input_types: &[Ty],
        inputs: &[Var],
        use_: FunctionUse,
        written: Option<&flux_ty::regions::TypeArgRegions>,
        item_regions: ItemRegions<'_>,
    ) -> Option<Vec<Var>> {
        let TyKind::FnDef(def) = ty.kind() else {
            return None;
        };
        if input_types.len() != def.sig.params().len() {
            return None;
        }
        let sigs = self.sigs;
        let sig = &sigs.fns[def.function];
        let Some(regions) = sigs.regions.fns.get(def.function) else {
            self.missing_trait_owner_regions(def.function, self.call_range);
            return None;
        };
        let range = self.call_range;
        let (lifetimes, type_vars) =
            self.item_instantiation(def.function, def.args, written, use_, range, item_regions)?;
        let mut map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        let selected = self.selected_source_signature(def.function, range).ok()?;
        let mut at = 0;
        for (i, &ty) in def.sig.params().iter().enumerate() {
            let source = if selected.is_some() {
                self.normalize(input_types[i])
            } else {
                input_types[i]
            };
            let n = self.slots(source) as usize;
            let actual = inputs.get(at..at + n)?;
            at += n;
            let (formal_ty, table) = selected.as_ref().map_or(
                (*sig.params.get(i)?, &**regions.params.get(i)?),
                |selected| (selected.params[i].ty, &*selected.params[i].regions),
            );
            let formal = self.instantiate_sig(formal_ty, table, &mut map, def.args, &type_vars);
            let formal = if selected.is_some() {
                self.selected_value_shape(formal_ty.subst(def.args), formal, ty, range)?
            } else {
                formal?
            };
            self.relate_types(
                source,
                actual,
                ty,
                &formal,
                if use_ == FunctionUse::CallableEquality {
                    Variance::Invariant
                } else {
                    Variance::Covariant
                },
                Category::CallArgument,
                range,
            );
        }
        if use_ == FunctionUse::CallableEquality
            && flux_ty::regions::method_early_lifetimes(self.items, self.sigs, def.function)
                .is_some_and(|indices| {
                    indices.into_iter().any(|index| {
                        inputs.iter().any(|input| {
                            self.holes.contains(input)
                                && self
                                    .callable_output_equivalent(lifetimes[index as usize], *input)
                        })
                    })
                })
        {
            let diagnostic = Diagnostic::new(
                range,
                "higher-ranked callbacks with signature lifetime bounds are not supported yet",
            );
            if !self.errors.contains(&diagnostic) {
                self.errors.push(diagnostic);
            }
            return None;
        }
        if use_ == FunctionUse::CallableEquality
            && type_vars.iter().flatten().any(|&fixed| {
                inputs.iter().any(|&input| {
                    self.holes.contains(&input) && self.callable_output_equivalent(fixed, input)
                })
            })
        {
            self.errors.push(Diagnostic::new(
                range,
                "function item type arguments cannot bind universal callback inputs",
            ));
            return None;
        }
        if selected.is_some() && at != inputs.len() {
            self.errors.push(Diagnostic::new(
                range,
                "selected method argument region rows do not match",
            ));
            return None;
        }
        let (ret, table) = selected
            .as_ref()
            .map_or((sig.ret, &*regions.ret), |selected| {
                (selected.ret.ty, &*selected.ret.regions)
            });
        let output = self.instantiate_sig(ret, table, &mut map, def.args, &type_vars);
        if selected.is_some() {
            self.selected_value_shape(ret.subst(def.args), output, def.sig.ret(), range)
        } else {
            output
        }
    }

    /// Matches `impl` block `imp`'s header, with generic arguments
    /// `impl_args`, to `header` (`Self` and the trait's arguments), whose
    /// slots are `header_vars`: binds the block's lifetimes and its type
    /// parameters' slots. Trait selection ignores lifetimes, so the block
    /// holds only where they are what its header says: a lifetime or type
    /// it names twice must be the same each time (`impl<'a> PartialEq for
    /// Token<'a>`, whose `Rhs` is `Token<'a>` too), and one it names as
    /// `'static` must be `'static`, as rustc's matching equates them.
    /// The trait's explicit lifetime arguments are invariant too, and bind
    /// the same impl parameters as its self type and type arguments.
    #[allow(clippy::too_many_arguments)]
    fn bind_impl(
        &mut self,
        imp: flux_hir::ImplId,
        impl_args: &[Ty],
        header: &[Ty],
        header_vars: &[Vec<Var>],
        trait_lifetimes: &[Var],
        range: TextRange,
        depth: u32,
        declaration_env: Option<&[ImplRegionGoal]>,
    ) -> Option<ImplBinding> {
        let sigs = self.sigs;
        let regions = sigs.regions.impls.get(imp)?;
        let mut binding = ImplBinding {
            lifetimes: vec![None; regions.names.len()],
            types: vec![None; impl_args.len()],
        };
        let mut eqs = Vec::new();
        if regions.trait_lifetimes.len() != trait_lifetimes.len() {
            return None;
        }
        for (&region, &actual) in regions.trait_lifetimes.iter().zip(trait_lifetimes) {
            match region {
                Region::Param(i) => {
                    let slot = binding.lifetimes.get_mut(i as usize)?;
                    match *slot {
                        Some(previous) => eqs.push((previous, actual)),
                        None => *slot = Some(actual),
                    }
                }
                Region::Static => eqs.push((STATIC, actual)),
                Region::Erased => {}
                Region::Late(_) => return None,
            }
        }
        let trait_args = sigs.impl_traits.get(imp).map_or(&[][..], |t| t.args);
        let patterns = std::iter::once(sigs.impls[imp]).chain(trait_args.iter().copied());
        let tables = std::iter::once(&regions.self_ty).chain(regions.trait_args.iter());
        let mut projected = Vec::new();
        for (k, (pattern, table)) in patterns.zip(tables).enumerate() {
            let (Some(&actual), Some(vars)) = (header.get(k), header_vars.get(k)) else {
                return None;
            };
            let substituted = pattern.subst(impl_args);
            let projection_env =
                declaration_env.filter(|_| pattern.has_aliases() && substituted != actual);
            if projection_env.is_none()
                && !flux_solve::fn_regions::same_binders(self.items, substituted, actual)
            {
                return None;
            }
            let (mut t, mut v) = (0, 0);
            if !self.match_at(
                pattern,
                table,
                &mut t,
                actual,
                vars,
                &mut v,
                &mut binding,
                &mut eqs,
                projection_env.is_some(),
            ) {
                return None;
            }
            if let Some(env) = projection_env {
                projected.push((k, pattern, table, actual, vars, env));
            }
        }
        for (index, pattern, table, actual, vars, env) in projected {
            // A projection can use any independently bound header argument,
            // including one written after its output. Remaining lifetimes
            // are existential, and missing type inputs stay unbound.
            for lifetime in &mut binding.lifetimes {
                if lifetime.is_none() {
                    *lifetime = Some(self.fresh());
                }
            }
            let (output, output_rows) = self.projected_header_rows(
                pattern,
                table,
                regions.header_selections.get(index)?,
                impl_args,
                &binding,
                env,
                depth,
            )?;
            if output != self.normalize(actual)
                || output_rows.len() != vars.len()
                || !flux_solve::fn_regions::same_binders(self.items, output, actual)
            {
                return None;
            }
            eqs.extend(output_rows.into_iter().zip(vars.iter().copied()));
        }
        // What its bounds say associated types are, which may name its
        // lifetimes and parameters too (`impl<'a, I: Iterator<Item = &'a
        // T>, T>`): those of the types the header binds.
        let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        let mut owned_equalities = None;
        for (index, (p, table)) in projections.iter().zip(&regions.projections).enumerate() {
            let instance = Ty::alias(p.alias).subst(impl_args);
            let TyKind::Alias(alias) = instance.kind() else {
                continue;
            };
            // A closure's `Output` binds the parameters it is, which
            // its header may not name (`B` of `impl<B, I, F: FnMut(I::Item)
            // -> B> Iterator for Map<I, F>`).
            // An ordinary output can likewise supply a type parameter's
            // regions after selection has determined its erased type.
            let has_input_recipe = !table.is_empty()
                || self.is_callable_output(alias)
                || !p.alias.family_args.is_empty();
            let can_bind_output = !has_input_recipe
                && alias.family_lifetimes == 0
                && alias.family_args.is_empty()
                && p.ty.has_params()
                && !p.ty.has_aliases()
                && binding
                    .types
                    .iter()
                    .zip(impl_args)
                    .any(|(row, &ty)| row.is_none() && self.slots(ty) != 0);
            if !has_input_recipe && !can_bind_output {
                continue;
            }
            let type_vars: Vec<Vec<Var>> = binding
                .types
                .iter()
                .map(|t| t.clone().unwrap_or_default())
                .collect();
            let actual = if alias.owner_lifetimes != 0
                && alias.family_lifetimes == 0
                && alias.family_args.is_empty()
            {
                let equalities = owned_equalities.get_or_insert_with(|| {
                    let mut equalities = Vec::new();
                    ranked_projections::extend_impl(self.items, sigs, imp, &mut equalities);
                    equalities
                });
                equalities
                    .iter()
                    .find(|scheme| scheme.index == index && scheme.alias == p.alias)
                    .and_then(|scheme| {
                        self.impl_owned_equality_output(
                            scheme,
                            alias,
                            &binding.lifetimes,
                            impl_args,
                            &type_vars,
                        )
                    })
            } else {
                let Some(alias_vars) = p
                    .alias
                    .args
                    .iter()
                    .map(|&arg| self.bound_slots(arg, impl_args, &type_vars))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                if p.alias.family_args.is_empty() {
                    self.normalize_regions(alias, &alias_vars, depth + 1)
                } else {
                    self.instantiate_sig(
                        Ty::alias(p.alias),
                        &[],
                        &mut |_| None,
                        impl_args,
                        &type_vars,
                    )
                }
            };
            // Without the associated type's slots, the block's lifetimes that
            // only this equality binds would be free to be anything.
            let binds_lifetimes = table.iter().any(|r| {
                matches!(*r, Region::Param(i) if binding.lifetimes.get(i as usize) == Some(&None))
            });
            let Some(actual) = actual else {
                if binds_lifetimes {
                    return None;
                }
                continue;
            };
            let actual_ty = self.normalize(instance);
            if can_bind_output && self.normalize(p.ty.subst(impl_args)) != actual_ty {
                continue;
            }
            let (mut t, mut v) = (0, 0);
            let mut candidate = binding.clone();
            let mut relations = Vec::new();
            if self.match_at(
                p.ty,
                table,
                &mut t,
                actual_ty,
                &actual,
                &mut v,
                &mut candidate,
                &mut relations,
                // Proving the bound relates the slots of projections in it.
                true,
            ) {
                binding = candidate;
                eqs.extend(relations);
            } else if binds_lifetimes {
                return None;
            }
        }
        // Impl lifetime parameters are existential at a selection. A binder
        // mentioned only in bounds (or not used at all) has no header slot to
        // bind it, but its fresh region still has to satisfy every impl bound.
        for lifetime in &mut binding.lifetimes {
            if lifetime.is_none() {
                *lifetime = Some(self.fresh());
            }
        }
        for (a, b) in eqs {
            self.equate(a, b, self.proving, range);
        }
        Some(binding)
    }

    #[allow(clippy::too_many_arguments)]
    fn match_at(
        &mut self,
        pattern: Ty,
        table: &[Region],
        t: &mut usize,
        actual: Ty,
        vars: &[Var],
        v: &mut usize,
        binding: &mut ImplBinding,
        eqs: &mut Vec<(Var, Var)>,
        defer_projections: bool,
    ) -> bool {
        let slot = |t: &mut usize,
                    v: &mut usize,
                    binding: &mut ImplBinding,
                    eqs: &mut Vec<(Var, Var)>|
         -> bool {
            let (r, var) = (table.get(*t).copied(), vars.get(*v).copied());
            *t += 1;
            *v += 1;
            match (r, var) {
                (Some(Region::Param(i)), Some(var)) => {
                    match binding.lifetimes.get_mut(i as usize) {
                        Some(slot @ None) => {
                            *slot = Some(var);
                            true
                        }
                        Some(Some(bound)) => {
                            eqs.push((*bound, var));
                            true
                        }
                        None => false,
                    }
                }
                (Some(Region::Static), Some(var)) => {
                    eqs.push((STATIC, var));
                    true
                }
                (Some(Region::Erased), Some(_)) => true,
                (Some(Region::Late(i)), Some(var)) => var == Var::MAX - i,
                _ => false,
            }
        };
        match (pattern.kind(), actual.kind()) {
            (TyKind::Param(p), _) => {
                let n = self.slots(actual) as usize;
                let Some(own) = vars.get(*v..*v + n) else {
                    return false;
                };
                *v += n;
                if own.iter().any(|&var| var >= self.vars) {
                    return false;
                }
                match binding.types.get_mut(p.index as usize) {
                    Some(slot @ None) => {
                        *slot = Some(own.to_vec());
                        true
                    }
                    Some(Some(bound)) if bound.len() == own.len() => {
                        eqs.extend(bound.iter().copied().zip(own.iter().copied()));
                        true
                    }
                    _ => false,
                }
            }
            (TyKind::Ref(_, a), TyKind::Ref(_, b)) => {
                slot(t, v, binding, eqs)
                    && self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
            }
            (TyKind::RawPtr(_, a), TyKind::RawPtr(_, b))
            | (TyKind::Array(a, _), TyKind::Array(b, _))
            | (TyKind::Slice(a), TyKind::Slice(b)) => {
                self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) if xs.len() == ys.len() => {
                xs.iter().zip(ys).all(|(&a, &b)| {
                    self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                })
            }
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) if x.strukt == y.strukt => {
                let n = self.items.structs[x.strukt].generics.lifetimes.len();
                (0..n).all(|_| slot(t, v, binding, eqs))
                    && xs.iter().zip(ys).all(|(&a, &b)| {
                        self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                    })
            }
            (TyKind::Opaque(x), TyKind::Opaque(y))
                if (x.function, x.index) == (y.function, y.index) =>
            {
                (0..x.lifetimes).all(|_| slot(t, v, binding, eqs))
                    && x.args.iter().zip(y.args).all(|(&a, &b)| {
                        self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                    })
            }
            (TyKind::Alias(a), TyKind::Alias(b))
                if flux_ty::regions::has_projection_inputs(self.items, a)
                    && a.trait_ == b.trait_
                    && a.name == b.name
                    && a.owner_lifetimes == b.owner_lifetimes
                    && a.family_lifetimes == b.family_lifetimes
                    && a.args.len() == b.args.len()
                    && a.family_args.len() == b.family_args.len() =>
            {
                // Abstract projections retain their occurrence inputs. Bind
                // those inputs in the same order as instantiate_family.
                (0..a.owner_lifetimes).all(|_| slot(t, v, binding, eqs))
                    && a.args.iter().zip(b.args).all(|(&a, &b)| {
                        self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                    })
                    && (0..a.family_lifetimes).all(|_| slot(t, v, binding, eqs))
                    && a.family_args.iter().zip(b.family_args).all(|(&a, &b)| {
                        self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                    })
            }
            (TyKind::Alias(_), _) if defer_projections => {
                // Leave the output row for the projection proof once its
                // inputs have been bound by the rest of the header.
                *t += self.slots(pattern) as usize;
                *v += self.slots(actual) as usize;
                *t <= table.len() && *v <= vars.len()
            }
            (TyKind::FnPtr(a), TyKind::FnPtr(b)) => {
                // Expand both contracts. Signature-bound regions use local
                // sentinels and can only match the same binder position;
                // external slots still bind the impl's real region parameters.
                // Walking the signature also binds generic captured types,
                // whose region slots are supplied by the actual input types.
                let an = self.slots(pattern) as usize;
                let bn = self.slots(actual) as usize;
                let (Some(at), Some(bv)) = (table.get(*t..*t + an), vars.get(*v..*v + bn)) else {
                    return false;
                };
                let rows_a = match a.regions {
                    Some(r) => {
                        let bound: Vec<_> = (0..r.bound).map(Region::Late).collect();
                        flux_ty::regions::instantiate_fn_pointer(
                            self.items,
                            a,
                            at,
                            &bound,
                            Region::Static,
                        )
                    }
                    None if a.inputs_output.iter().all(|&ty| self.slots(ty) == 0) => {
                        Some(vec![Vec::new(); a.inputs_output.len()])
                    }
                    None => None,
                };
                let rows_b = match b.regions {
                    Some(r) => {
                        let bound: Vec<_> = (0..r.bound).map(|i| Var::MAX - i).collect();
                        self.instantiate_pointer(b, bv, &bound)
                    }
                    None if b.inputs_output.iter().all(|&ty| self.slots(ty) == 0) => {
                        Some(vec![Vec::new(); b.inputs_output.len()])
                    }
                    None => None,
                };
                let (Some(rows_a), Some(rows_b)) = (rows_a, rows_b) else {
                    return false;
                };
                if rows_a.len() != rows_b.len() {
                    return false;
                }
                *t += an;
                *v += bn;
                for (((&a, &b), own), actual) in a
                    .inputs_output
                    .iter()
                    .zip(b.inputs_output)
                    .zip(&rows_a)
                    .zip(&rows_b)
                {
                    let (mut t, mut v) = (0, 0);
                    if !self.match_at(
                        a,
                        own,
                        &mut t,
                        b,
                        actual,
                        &mut v,
                        binding,
                        eqs,
                        defer_projections,
                    ) || t != own.len()
                        || v != actual.len()
                    {
                        return false;
                    }
                }
                true
            }
            (TyKind::Dynamic(a), TyKind::Dynamic(b))
                if a.trait_ == b.trait_ && a.assoc_names == b.assoc_names =>
            {
                (0..flux_ty::regions::object_own_slots(self.items, a))
                    .all(|_| slot(t, v, binding, eqs))
                    && flux_ty::regions::object_region_types(self.items, a)
                        .zip(flux_ty::regions::object_region_types(self.items, b))
                        .all(|(a, b)| {
                            self.match_at(a, table, t, b, vars, v, binding, eqs, defer_projections)
                        })
            }
            _ => {
                // Types without slots of their own to bind.
                let n = self.slots(actual) as usize;
                *v += n;
                self.slots(pattern) == 0 && n == 0
            }
        }
    }

    /// Relates `sub`'s slots to `sup`'s, both of type `ty` (walked):
    /// `sub` is a subtype of `sup`, at variance `variance`.
    fn relate(
        &mut self,
        ty: Ty,
        sub: &[Var],
        sup: &[Var],
        variance: Variance,
        category: Category,
        range: TextRange,
    ) {
        if sub.len() != sup.len() {
            // Types flux cannot match slot by slot: every lifetime of
            // each outlives every one of the other.
            for &a in sub {
                for &b in sup {
                    self.equate(a, b, Category::Boring, range);
                }
            }
            return;
        }
        let mut next = 0;
        self.relate_at(ty, sub, sup, &mut next, variance, category, range);
    }

    /// Relate values whose types can differ in nested pointer binders. Bound
    /// regions are part of a callable contract, even when neither value has
    /// any free region slots. Walk both types before using the erased slot walk.
    #[allow(clippy::too_many_arguments)]
    fn relate_types(
        &mut self,
        source: Ty,
        sub: &[Var],
        target: Ty,
        sup: &[Var],
        variance: Variance,
        category: Category,
        range: TextRange,
    ) {
        // Resolve nested projections before counting child slots. The rows
        // already describe the normalized types, in structural order.
        let source = self.normalize(source);
        let target = self.normalize(target);
        if source == target {
            return self.relate(target, sub, sup, variance, category, range);
        }
        if variance == Variance::Bivariant {
            return;
        }
        let mut children = Vec::new();
        let mut roots = 0;
        match (source.kind(), target.kind()) {
            (TyKind::FnPtr(a), TyKind::FnPtr(b)) => {
                if matches!(variance, Variance::Covariant | Variance::Invariant) {
                    self.pointer_subtype(a, sub, b, sup, range);
                }
                if matches!(variance, Variance::Contravariant | Variance::Invariant) {
                    self.pointer_subtype(b, sup, a, sub, range);
                }
                return;
            }
            (TyKind::Dynamic(a), TyKind::Dynamic(b))
                if a.trait_ == b.trait_
                    && flux_ty::fn_trait_kind(self.items, a.trait_).is_some() =>
            {
                self.relate_callable_objects((a, sub), (b, sup), variance, category, range);
                return;
            }
            (TyKind::Ref(a, x), TyKind::Ref(b, y)) if a == b => {
                roots = 1;
                children.push((
                    x,
                    y,
                    if a == Mutability::Mut {
                        Variance::Invariant
                    } else {
                        Variance::Covariant
                    },
                ));
            }
            (TyKind::RawPtr(a, x), TyKind::RawPtr(b, y)) if a == b => {
                children.push((
                    x,
                    y,
                    if a == Mutability::Mut {
                        Variance::Invariant
                    } else {
                        Variance::Covariant
                    },
                ));
            }
            (TyKind::Array(x, _), TyKind::Array(y, _))
            | (TyKind::Array(x, _), TyKind::Slice(y))
            | (TyKind::Slice(x), TyKind::Slice(y)) => children.push((x, y, Variance::Covariant)),
            (TyKind::Tuple(a), TyKind::Tuple(b)) if a.len() == b.len() => {
                children.extend(a.iter().zip(b).map(|(&a, &b)| (a, b, Variance::Covariant)));
            }
            (TyKind::Adt(a, x), TyKind::Adt(b, y)) if a == b && x.len() == y.len() => {
                roots = self.items.structs[a.strukt].generics.lifetimes.len();
                let def = self.sigs.regions.structs.get(a.strukt);
                for (i, (&x, &y)) in x.iter().zip(y).enumerate() {
                    let v = def
                        .and_then(|d| d.variances.get(roots + i))
                        .copied()
                        .unwrap_or(Variance::Invariant);
                    children.push((x, y, v));
                }
            }
            _ => {
                // Other erased-type differences retain their existing slot
                // relation; callable differences must reach a structural arm.
                return self.relate(target, sub, sup, variance, category, range);
            }
        }
        let (Some(source_row), Some(target_row)) = (
            RegionRow::new(self.items, source, sub),
            RegionRow::new(self.items, target, sup),
        ) else {
            self.errors.push(Diagnostic::new(
                range,
                "nested function pointer region metadata is not supported yet",
            ));
            return;
        };
        let root_variance = |i| match target_row.ty.kind() {
            TyKind::Adt(a, _) => self
                .sigs
                .regions
                .structs
                .get(a.strukt)
                .and_then(|d| d.variances.get(i))
                .copied()
                .unwrap_or(Variance::Invariant),
            _ => Variance::Covariant,
        };
        let roots_variance: Vec<_> = (0..roots).map(root_variance).collect();
        let mut from = source_row.cursor();
        let mut to = target_row.cursor();
        let (Some(source_roots), Some(target_roots)) = (from.roots(roots), to.roots(roots)) else {
            self.errors.push(Diagnostic::new(
                range,
                "region root metadata is not supported yet",
            ));
            return;
        };
        for ((&a, &b), v) in source_roots.iter().zip(target_roots).zip(roots_variance) {
            match variance.xform(v) {
                Variance::Covariant => self.outlives(a, b, category, range),
                Variance::Contravariant => self.outlives(b, a, category, range),
                Variance::Invariant => self.equate(a, b, category, range),
                Variance::Bivariant => {}
            }
        }
        for (x, y, v) in children {
            let (Some(source), Some(target)) = (from.child(self.items, x), to.child(self.items, y))
            else {
                self.errors.push(Diagnostic::new(
                    range,
                    "nested function pointer region metadata is not supported yet",
                ));
                return;
            };
            self.relate_types(
                source.ty,
                source.vars,
                target.ty,
                target.vars,
                variance.xform(v),
                category,
                range,
            );
        }
        debug_assert!(
            from.is_empty() && to.is_empty(),
            "structural relation consumes complete region rows"
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn relate_at(
        &mut self,
        ty: Ty,
        sub: &[Var],
        sup: &[Var],
        next: &mut usize,
        variance: Variance,
        category: Category,
        range: TextRange,
    ) {
        let of = |m: Mutability| match m {
            Mutability::Not => Variance::Covariant,
            Mutability::Mut => Variance::Invariant,
        };
        let slot = |cx: &mut Self, next: &mut usize, v: Variance| {
            let (Some(&a), Some(&b)) = (sub.get(*next), sup.get(*next)) else {
                return;
            };
            *next += 1;
            match v {
                Variance::Covariant => cx.outlives(a, b, category, range),
                Variance::Contravariant => cx.outlives(b, a, category, range),
                Variance::Invariant => cx.equate(a, b, category, range),
                Variance::Bivariant => {}
            }
        };
        match ty.kind() {
            TyKind::Ref(m, inner) => {
                slot(self, next, variance);
                self.relate_at(
                    inner,
                    sub,
                    sup,
                    next,
                    variance.xform(of(m)),
                    category,
                    range,
                );
            }
            TyKind::RawPtr(m, inner) => self.relate_at(
                inner,
                sub,
                sup,
                next,
                variance.xform(of(m)),
                category,
                range,
            ),
            TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.relate_at(t, sub, sup, next, variance, category, range)
            }
            TyKind::Tuple(list) => {
                for &t in list {
                    self.relate_at(t, sub, sup, next, variance, category, range);
                }
            }
            TyKind::Adt(adt, args) => {
                let sigs = self.sigs;
                let def = sigs.regions.structs.get(adt.strukt);
                let n = self.items.structs[adt.strukt].generics.lifetimes.len();
                let var = |k: usize| {
                    def.and_then(|d| d.variances.get(k).copied())
                        .unwrap_or(Variance::Invariant)
                };
                for k in 0..n {
                    slot(self, next, variance.xform(var(k)));
                }
                for (j, &t) in args.iter().enumerate() {
                    let v = variance.xform(var(n + j));
                    self.relate_at(t, sub, sup, next, v, category, range);
                }
            }
            TyKind::FnDef(def) => {
                let v = variance.xform(Variance::Invariant);
                for _ in 0..def.fixed_region_count() {
                    slot(self, next, v);
                }
                for &arg in def.args {
                    self.relate_at(arg, sub, sup, next, v, category, range);
                }
            }
            TyKind::Closure(_, args) => {
                let upvars = flux_ty::ClosureArgs::split(args).upvars;
                let v = variance.xform(Variance::Invariant);
                self.relate_at(upvars, sub, sup, next, v, category, range);
            }
            TyKind::FnPtr(sig) => {
                if let Some(r) = sig.regions {
                    let (free, types) =
                        flux_ty::regions::fn_pointer_variances(self.items, self.sigs, sig)
                            .unwrap_or_else(|| {
                                (
                                    vec![Variance::Invariant; r.free as usize],
                                    vec![Variance::Invariant; r.types.len()],
                                )
                            });
                    for v in free {
                        slot(self, next, variance.xform(v));
                    }
                    for (&ty, v) in r.types.iter().zip(types) {
                        self.relate_at(ty, sub, sup, next, variance.xform(v), category, range);
                    }
                }
            }
            TyKind::Alias(alias) if flux_ty::regions::has_projection_inputs(self.items, alias) => {
                let invariant = variance.xform(Variance::Invariant);
                for _ in 0..alias.owner_lifetimes {
                    slot(self, next, invariant);
                }
                for &ty in alias.args {
                    self.relate_at(ty, sub, sup, next, invariant, category, range);
                }
                for _ in 0..alias.family_lifetimes {
                    slot(self, next, invariant);
                }
                for &ty in alias.family_args {
                    self.relate_at(ty, sub, sup, next, invariant, category, range);
                }
            }
            // As in rustc, invariant in what it captures.
            TyKind::Opaque(opaque) => {
                let v = variance.xform(Variance::Invariant);
                for _ in 0..opaque.lifetimes {
                    slot(self, next, v);
                }
                for &t in opaque.args {
                    self.relate_at(t, sub, sup, next, v, category, range);
                }
            }
            // Covariant in its lifetime bound.
            TyKind::Dynamic(object) => {
                slot(self, next, variance);
                for _ in 1..flux_ty::regions::object_own_slots(self.items, object) {
                    slot(self, next, variance.xform(Variance::Invariant));
                }
                for ty in flux_ty::regions::object_region_types(self.items, object) {
                    self.relate_at(
                        ty,
                        sub,
                        sup,
                        next,
                        variance.xform(Variance::Invariant),
                        category,
                        range,
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod graph_tests {
    use super::*;

    #[test]
    fn normalization_tracks_projection_environment() {
        let (_, _, hir) = flux_hir::lower_text("family.rs", "trait Family { type Value; }");
        let (sigs, errors) = flux_ty::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (trait_, data) = hir.items.traits.iter().next().unwrap();
        let trait_ref = flux_ty::TraitRef {
            trait_,
            name: data.name,
            args: &[],
        };
        let param = Ty::param(0, flux_intern::Symbol::intern("T"));
        let alias = flux_solve::traits::alias_of(
            &hir.items,
            trait_ref,
            param,
            flux_intern::Symbol::intern("Value"),
        );
        let body = Body::empty(None);
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &hir.items, &sigs, &requirements);
        assert_eq!(cx.normalize(Ty::alias(alias)), Ty::alias(alias));
        cx.normalization
            .projections_mut()
            .push(flux_ty::Projection {
                alias,
                ty: Ty::BOOL,
            });
        assert_eq!(cx.normalize(Ty::alias(alias)), Ty::BOOL);
        cx.normalization.projections_mut()[0].ty = Ty::UNIT;
        assert_eq!(cx.normalize(Ty::alias(alias)), Ty::UNIT);
        cx.normalization
            .memberships_mut()
            .push(trait_ref.with_self(param));
        cx.normalization.projections_mut().clear();
        assert_eq!(cx.normalize(Ty::alias(alias)), Ty::alias(alias));
    }

    #[test]
    fn closing_known_regions_tracks_changes_to_trial_edges() {
        let body = Body::empty(None);
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &items, &sigs, &requirements);
        cx.new_universal("'static".into());
        let a = cx.new_universal("'a".into());
        let b = cx.new_universal("'b".into());
        let c = cx.new_universal("'c".into());
        cx.known_pairs.extend([(a, b), (b, c)]);
        cx.close_known();
        cx.close_known();
        assert!(cx.known(1, 3));

        cx.known_pairs.truncate(1);
        cx.known_pairs.push((c, b));
        cx.close_known();
        assert!(!cx.known(1, 3));
        assert!(cx.known(3, 2));

        let static_region = cx.universal[0].0;
        cx.known_pairs.push((b, static_region));
        cx.new_universal("'unrelated".into());
        cx.close_known();
        assert!(cx.known(1, 4));
        assert!(cx.known(3, 4));
        assert!(cx.known(4, 4));
        assert!(!cx.known(4, 1));
        assert_eq!(cx.known.len(), 3);
    }

    #[test]
    fn caller_reachability_reuses_committed_edges_without_keeping_trial_equalities() {
        let body = Body::empty(None);
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &items, &sigs, &requirements);
        cx.new_universal("'static".into());
        let a = cx.new_universal("'a".into());
        let b = cx.new_universal("'b".into());
        cx.known_pairs.push((a, b));
        cx.close_known();

        let range = TextRange::default();
        let slot = cx.fresh();
        cx.outlives(slot, a, Category::CallArgument, range);
        assert!(!cx.caller_equalities_fit(&[(b, slot)]));
        assert!(cx.caller_equalities_fit(&[]));

        let later = cx.fresh();
        cx.outlives(b, later, Category::CallArgument, range);
        assert!(!cx.caller_equalities_fit(&[(later, slot)]));
        assert!(cx.caller_equalities_fit(&[]));

        cx.outlives(later, slot, Category::CallArgument, range);
        assert!(!cx.caller_equalities_fit(&[]));
    }

    #[test]
    fn closure_type_tests_distinguish_proof_lifetimes() {
        let body = Body::empty(None);
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &items, &sigs, &requirements);
        cx.new_universal("'static".into());
        let input = cx.new_universal("'input".into());
        let proof = cx.new_universal("'proof".into());
        cx.closure_ext
            .extend([Some(Ext::Static), Some(Ext::Arg(0))]);
        let range = TextRange::default();
        cx.own_requirements.push((Ext::Static, Ext::Arg(0), range));
        let ty = Ty::param(0, flux_intern::Symbol::intern("T"));
        cx.type_tests
            .extend([(ty, input, range), (ty, proof, range)]);
        cx.close_known();
        let solution = cx.solve(&Points::new(&body), &[], &[]);

        let errors = cx.check_type_tests(&solution);
        assert_eq!(cx.own_type_requirements, [(ty, Ext::Arg(0), range)]);
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].message,
            "the parameter type `T` may not live long enough"
        );
    }

    #[test]
    fn temporary_slots_keep_short_lists_inline_and_spill_without_truncation() {
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let requirements = Requirements::default();
        let reference = Ty::new(TyKind::Ref(Mutability::Not, Ty::UNIT));
        for n in [0, 1, 4, 5, 65_536] {
            let ty = Ty::tuple(&vec![reference; n]);
            let mut body = Body::empty(None);
            let local = body.locals.alloc(crate::LocalDecl {
                ty,
                kind: crate::LocalKind::Return,
            });
            let mut cx = Cx::new(&body, &items, &sigs, &requirements);
            let base = 70_000;
            cx.local_base = vec![base, base + n as u32];
            let vars = cx.local_vars(local);
            assert_eq!(vars.len(), n);
            assert_eq!(vars.spilled(), n > 4);
            assert!(vars.iter().copied().eq(base..base + n as u32));
            let (_, slots) = cx.place_regions(&local.into());
            assert_eq!(slots, vars);
            if n > 0 {
                let (field_ty, slots) = cx.place_regions(&Place::from(local).field(n as u32 - 1));
                assert_eq!(field_ty, reference);
                assert_eq!(&slots[..], &[base + n as u32 - 1]);
                assert!(!slots.spilled());
                let (_, slots) = cx.place_regions(&Place::from(local).field(0).deref());
                assert!(slots.is_empty());
                assert!(!slots.spilled());
            }
            // Field instantiation writes directly into inline storage,
            // including a large spill.
            let mut instantiated = Slots::new();
            let own = vec![Region::Static; n];
            assert!(cx.inst(
                ty,
                &own,
                &mut 0,
                &mut |_| Some(STATIC),
                &[],
                &[] as &[&[Var]],
                &mut instantiated,
            ));
            assert_eq!(instantiated.len(), n);
            assert_eq!(instantiated.spilled(), n > 4);
            assert!(instantiated.iter().all(|&v| v == STATIC));
        }
    }

    #[test]
    fn flat_graph_preserves_order_and_components() {
        let graph = Adjacency::new(
            6,
            [(0, 1), (0, 2), (1, 3), (2, 3), (3, 1), (4, 4)].into_iter(),
        );
        assert_eq!(&graph[0], &[1, 2]);
        assert!(graph[5].is_empty());
        let (scc, order) = tarjan(&graph);
        assert_eq!(scc[1], scc[3]);
        assert_ne!(scc[0], scc[2]);
        assert_ne!(scc[4], scc[5]);
        assert_eq!(order.len(), 5);
        for from in 0..6 {
            for &to in &graph[from] {
                assert!(scc[to as usize] <= scc[from]);
            }
        }
    }

    #[test]
    fn flat_graph_handles_long_cycles_without_recursion() {
        let n = 20_000;
        let graph = Adjacency::new(n, (0..n as u32).map(|i| (i, (i + 1) % n as u32)));
        let (scc, order) = tarjan(&graph);
        assert_eq!(order, [0]);
        assert!(scc.iter().all(|&c| c == 0));
    }
    #[test]
    fn structural_auto_supertraits_keep_selected_impl_outlives() {
        for projection in [false, true] {
            for (bound, expected) in [("", false), (":'static", true)] {
                let field = if projection {
                    "<Source<T>as Family>::Out"
                } else {
                    "Guard<T>"
                };
                let source = format!(
                    "struct Guard<T>(core::marker::PhantomData<T>);unsafe impl<T:'static>Send for Guard<T>{{}}trait Family{{type Out;}}struct Source<T>(core::marker::PhantomData<T>);impl<T>Family for Source<T>{{type Out=Guard<T>;}}struct W<T>({field});trait Typed:Send{{}}impl<T{bound}>Typed for W<T>{{}}fn main(){{}}"
                );
                let (_, _, hir) = flux_hir::lower_text("selected_auto_lifetime.rs", &source);
                assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
                let (sigs, diagnostics) = flux_ty::signatures_checked(&hir.items, true, None);
                assert!(diagnostics.is_empty(), "{diagnostics:?}");
                let imp = hir
                    .items
                    .impls
                    .iter()
                    .find(|(id, _)| {
                        sigs.impl_traits
                            .get(*id)
                            .is_some_and(|t| t.name.as_str() == "Typed")
                    })
                    .unwrap()
                    .0;
                // The admitted static prerequisite must remain an obligation
                // of the selected impl, including through a projected field.
                assert_eq!(
                    impl_supertraits_match(&hir.items, &sigs, imp),
                    Some(expected),
                    "projection={projection}, bound={bound}"
                );
            }
        }
    }

    #[test]
    fn sinks_keeps_slot_alignment_after_dyn_and_handles_mut_ptr_and_cells() {
        let source = r#"
            use core::cell::{Cell, RefCell, UnsafeCell};
            trait Tr {}
            fn probe<'a, 'b, 'c, 'd, 'e, 'f>(
                _a: (
                    &'a (dyn Tr + 'b),
                    &'c mut &'d i32,
                    *mut &'e i32,
                    UnsafeCell<&'f i32>,
                    Cell<&'f i32>,
                    RefCell<&'f i32>,
                ),
            ) {}
        "#;
        let (_, _, hir) = flux_hir::lower_text("sinks.rs", source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, diagnostics) = flux_ty::signatures(&hir.items);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let (probe, _) = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "probe")
            .unwrap();
        let ty = sigs.fns[probe].params[0];
        let body = Body::empty(None);
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, &hir.items, &sigs, &requirements);
        let count = cx.slots(ty);
        // Slots: 0: &'a, 1: dyn Tr + 'b, 2: &'c mut, 3: &'d, 4: &'e (*mut),
        // 5: &'f (UnsafeCell), 6: &'f (Cell), 7: &'f (RefCell).
        assert_eq!(count, 8);
        let vars: Vec<Var> = (0..count).collect();
        let mut next = 0;
        let mut sinks = Vec::new();
        cx.sinks(ty, &vars, &mut next, false, &mut Vec::new(), &mut sinks);
        assert_eq!(next, count as usize);
        let sink_vars: Vec<Var> = sinks.iter().map(|&(v, _)| v).collect();
        assert_eq!(sink_vars, vec![3, 4, 5, 6, 7]);
        assert_eq!(sinks[0].1, vec![2]);
    }

    #[test]
    fn end_set_spills_past_64_and_preserves_sorted_iteration() {
        let mut a = EndSet::default();
        assert!(a.is_empty());
        assert_eq!(a.first(), None);
        a.insert(63);
        a.insert(2);
        a.insert(130);
        let mut b = EndSet::default();
        b.insert(0);
        b.insert(64);
        b.insert(130);
        a.union_with(&b);
        assert_eq!(a.first(), Some(0));
        assert!(a.contains(64));
        assert!(a.contains(130));
        assert!(!a.contains(65));
        assert_eq!(a.iter().collect::<Vec<_>>(), vec![0, 2, 63, 64, 130]);
    }
}
