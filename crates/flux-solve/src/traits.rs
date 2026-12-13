//! Whether predicates hold outside of bodies: the bounds of items and
//! the supertraits they imply, whether a type implements a trait given
//! the bounds in scope, what associated types normalize to, and which
//! function a call of a trait's method calls once its types are known.
//!
//! Inside a body, where types have variables, inference selects `impl`
//! blocks itself (`flux_ty`'s `infer`); here every type is known, up to
//! the generic parameters in scope, which are treated as distinct types
//! that implement what their bounds say.

mod caller;

use caller::BoundMatching;

use flux_hir::{FunctionId, ImplId, ItemTree, Owner, StructId, TraitId};
use flux_intern::{Symbol, kw, sym};

use crate::ty::{AliasTy, ClosureArgs, GenericArgs, Mutability, OpaqueTy, Ty, TyKind};
use crate::{ConstInstance, Instance, Signatures};
use flux_ty_ir::traits::{Bounds, Predicate, Projection, TraitRef};

/// Result of a rigid proof query. An unproven goal can be absent or ambiguous;
/// it is never evidence that an implementation cannot exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evaluation {
    /// The query has a complete proof.
    Proven,
    /// The available evidence does not establish a unique proof.
    Unproven,
    /// Proof search hit an inductive cycle or exhausted its recursion budget.
    Overflow,
}

impl Evaluation {
    fn from_proof(proven: bool, overflowed: bool) -> Self {
        if proven {
            Self::Proven
        } else if overflowed {
            Self::Overflow
        } else {
            Self::Unproven
        }
    }
}

/// Implicit `Sized` requirements of type parameters, in their owner's indices.
/// Explicit predicates remain separate so source diagnostics retain their spans.
pub fn implicit_sized_predicates(
    items: &ItemTree,
    sigs: &Signatures,
    generics: &flux_hir::Generics,
    first: usize,
) -> Vec<Predicate> {
    let Some(sized) = sigs.builtins.sized else {
        return Vec::new();
    };
    generics
        .params
        .iter()
        .enumerate()
        .filter(|(_, param)| !param.is_const() && !param.maybe_unsized)
        .map(|(index, param)| Predicate {
            self_ty: Ty::param((first + index) as u32, param.name),
            trait_ref: TraitRef {
                trait_: sized,
                name: items.traits[sized].name,
                args: &[],
            },
        })
        .collect()
}

/// `<self_ty as trait_ref>::name`.
pub fn alias_of(items: &ItemTree, trait_ref: TraitRef, self_ty: Ty, name: Symbol) -> AliasTy {
    let args = if trait_ref.args.is_empty() {
        Ty::list(&[self_ty])
    } else {
        let mut list = Vec::with_capacity(1 + trait_ref.args.len());
        list.push(self_ty);
        list.extend_from_slice(trait_ref.args);
        Ty::list(&list)
    };
    AliasTy {
        trait_: trait_ref.trait_,
        trait_name: trait_ref.name,
        name,
        args,
        owner_lifetimes: items.traits[trait_ref.trait_].generics.lifetimes.len() as u32,
        family_lifetimes: items.traits[trait_ref.trait_]
            .types
            .iter()
            .find(|ty| ty.name == name)
            .map_or(0, |ty| ty.generics.lifetimes.len() as u32),
        family_args: &[],
    }
}

/// How many generic parameters come before an associated item's own:
/// its `impl` block's, or its trait's and `Self`.
pub fn owner_param_count(items: &ItemTree, owner: Option<Owner>) -> usize {
    match owner {
        Some(Owner::Impl(imp)) => items.impls[imp].generics.len(),
        Some(Owner::Trait(t)) => 1 + items.traits[t].generics.len(),
        None => 0,
    }
}

/// `Self: Tr<P..>` for trait `t`, in terms of its own parameters.
pub fn trait_self_predicate(items: &ItemTree, t: TraitId) -> Predicate {
    let data = &items.traits[t];
    let args = crate::params_of(&data.generics, 1);
    Predicate {
        self_ty: Ty::param(0, kw::SelfUpper),
        trait_ref: TraitRef {
            trait_: t,
            name: data.name,
            args: Ty::list(&args),
        },
    }
}

/// The bounds of an associated item's owner: an `impl` block's, or a
/// trait's (`Self: Tr` first).
pub fn owner_predicates(
    items: &ItemTree,
    sigs: &Signatures,
    owner: Option<Owner>,
) -> Vec<Predicate> {
    let mut out = Vec::new();
    match owner {
        Some(Owner::Impl(imp)) => {
            out.extend(sigs.impl_predicates.get(imp).into_iter().flatten().copied());
        }
        Some(Owner::Trait(t)) => {
            out.push(trait_self_predicate(items, t));
            out.extend(sigs.trait_predicates.get(t).into_iter().flatten().copied());
        }
        None => {}
    }
    out
}

/// The bounds a function's body may rely on: its owner's (`Self: Tr` in
/// a trait), then its own, in terms of all its parameters, not yet
/// elaborated with supertraits.
pub fn predicates_of(items: &ItemTree, sigs: &Signatures, function: FunctionId) -> Vec<Predicate> {
    let mut out = owner_predicates(items, sigs, items.functions[function].owner);
    out.extend(
        sigs.fn_predicates
            .get(function)
            .into_iter()
            .flatten()
            .copied(),
    );
    out
}

/// What the bounds in scope in `function` say associated types are: its
/// owner's, then its own, then what their traits imply.
pub fn projections_of(
    items: &ItemTree,
    sigs: &Signatures,
    function: FunctionId,
) -> Vec<Projection> {
    let mut out = declared_projections(items, sigs, function);
    out.extend(implied_projections(
        sigs,
        &elaborate(sigs, &predicates_of(items, sigs, function)),
    ));
    out
}

/// Equalities belonging to caller proofs, rather than associated-type
/// declarations. Preserve their provenance before substitution: a declaration
/// Self can itself be an alias at a use site.
pub fn caller_projections_of(
    items: &ItemTree,
    sigs: &Signatures,
    function: FunctionId,
) -> Vec<Projection> {
    let mut out = caller_owner_projections(sigs, items.functions[function].owner);
    out.extend(
        sigs.fn_projections
            .get(function)
            .into_iter()
            .flatten()
            .copied(),
    );
    out.extend(caller_supertrait_projections(
        sigs,
        &elaborate(sigs, &predicates_of(items, sigs, function)),
    ));
    out
}

/// Caller-only equalities of an associated item's owner.
pub fn caller_owner_projections_of(
    items: &ItemTree,
    sigs: &Signatures,
    owner: Option<Owner>,
) -> Vec<Projection> {
    let mut out = caller_owner_projections(sigs, owner);
    out.extend(caller_supertrait_projections(
        sigs,
        &elaborate(sigs, &owner_predicates(items, sigs, owner)),
    ));
    out
}

/// Written owner bounds, excluding associated-type declaration equalities.
pub fn caller_owner_projections(sigs: &Signatures, owner: Option<Owner>) -> Vec<Projection> {
    let mut out = Vec::new();
    match owner {
        Some(Owner::Impl(imp)) => {
            out.extend(
                sigs.impl_projections
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        Some(Owner::Trait(t)) => {
            if let Some(sig) = sigs.traits.get(t) {
                out.extend(sig.header_projections.iter().copied());
            }
        }
        None => {}
    }
    out
}

/// Header equalities implied by a bound, excluding those originating in
/// associated type declarations.
pub fn caller_supertrait_projections(sigs: &Signatures, env: &[Predicate]) -> Vec<Projection> {
    let mut out = Vec::new();
    let self_param = Ty::param(0, flux_intern::kw::SelfUpper);
    for p in env {
        let Some(sig) = sigs.traits.get(p.trait_ref.trait_) else {
            continue;
        };
        let args: Vec<Ty> = std::iter::once(p.self_ty)
            .chain(p.trait_ref.args.iter().copied())
            .collect();
        out.extend(
            sig.implied
                .iter()
                .filter(|q| {
                    q.alias.args[0] == self_param
                        || sig
                            .projected_supertraits
                            .contains(&alias_predicate(q.alias))
                })
                .map(|q| q.subst(&args)),
        );
    }
    out
}

/// Independent implementation evidence for a moved supertrait equality. A
/// separate caller membership on the canonical receiver shadows impl evidence,
/// even when an impl could apply. Equalities for the key being justified are
/// excluded from requirement proofs and RHS normalization to avoid circularity.
pub fn signature_impl_evidence(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    unsized_params: &[bool],
    caller: &[Projection],
    required: Projection,
) -> bool {
    let alias = required.alias;
    let normalize_key = |a: AliasTy| a.map_args(|ty| normalize(items, sigs, caller, ty));
    let goal = alias_predicate(alias);
    if env.iter().any(|p| {
        p.self_ty == goal.self_ty
            && p.trait_ref.trait_ == goal.trait_ref.trait_
            && crate::ty::map_list(p.trait_ref.args, |ty| normalize(items, sigs, caller, ty))
                == goal.trait_ref.args
    }) {
        return false;
    }
    let independent: Vec<_> = caller
        .iter()
        .copied()
        .filter(|p| normalize_key(p.alias) != alias)
        .collect();
    let proof = RigidSolver::new(items, sigs, env, &independent, unsized_params)
        .original_memberships_only();
    let Some((imp, args)) = proof.select_impl(goal) else {
        return false;
    };
    let Some(ty) = instantiate_impl_type(sigs, imp, alias, &args) else {
        return false;
    };
    let provided = Projection { alias, ty };
    proof.normalize_rhs(provided) == proof.normalize_rhs(required)
}

/// Trait solving for rigid caller parameters, without inference-variable
/// unification. Keeps original memberships distinct from normalized keys so
/// rewriting an equality cannot manufacture independent impl evidence.
pub struct RigidSolver<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    env: Vec<Predicate>,
    memberships: &'a [Predicate],
    abstract_outputs: &'a [Predicate],
    projections: &'a [Projection],
    unsized_params: &'a [bool],
    depth: std::cell::Cell<u32>,
    bound_matching: BoundMatching,
    normalizations: std::cell::RefCell<rustc_hash::FxHashMap<(Ty, Option<AliasTy>), Ty>>,
    memberships_proven: std::cell::RefCell<rustc_hash::FxHashMap<Predicate, bool>>,
    proof_cuts: std::cell::Cell<u32>,
    overflowed: std::cell::Cell<bool>,
    /// How many queries of this context are running, each inside the last.
    running: std::cell::Cell<u32>,
    /// Whether the outermost running query reached the recursion limit.
    /// It gives up then, as rustc does: searching on would visit a tree as
    /// deep as the limit.
    exhausted: std::cell::Cell<bool>,
    normalizing: std::cell::RefCell<rustc_hash::FxHashSet<(Ty, Option<AliasTy>)>>,
}

/// How deep a rigid proof goes. `CoinductiveMemo` has one bit for each
/// active goal. Normalization re-entry shares the limit: an auto-trait
/// proof can cross several library containers per field.
const RIGID_RECURSION_LIMIT: usize = u128::BITS as usize;

/// How deep a global proof goes: a goal that keeps growing gets this far.
const GLOBAL_RECURSION_LIMIT: usize = 256;

/// How many selections can be inside each other. Each one is many stack
/// frames, as it judges bounds and normalizes their types.
const SELECTION_RECURSION_LIMIT: usize = 32;

/// How deep types are normalized, revealed and matched. A deeper associated
/// or opaque type stays as it is, and matches nothing.
pub(crate) const TYPE_RECURSION_LIMIT: u32 = 64;

/// How deep `may_hold` follows the bounds of `impl` blocks before it
/// answers "perhaps".
pub(crate) const MAY_HOLD_RECURSION_LIMIT: u32 = 8;

/// Reuse proofs that depend on the same still-active coinductive hypotheses.
pub struct CoinductiveMemo<Goal> {
    frames: Vec<CoinductiveFrame>,
    next_frame: u64,
    dependencies: u128,
    uses: u32,
    answers: rustc_hash::FxHashMap<Goal, usize>,
    proofs: Vec<CoinductiveProof>,
}

struct CoinductiveFrame {
    id: u64,
    dependents: Vec<usize>,
}

#[derive(Clone, Copy, Default)]
struct CoinductiveProof {
    dependencies: u128,
    frame: u64,
}

impl<Goal> Default for CoinductiveMemo<Goal> {
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            next_frame: 0,
            dependencies: 0,
            uses: 0,
            answers: Default::default(),
            proofs: Vec::new(),
        }
    }
}

impl<Goal: Eq + std::hash::Hash> CoinductiveMemo<Goal> {
    pub fn reset(&mut self) {
        self.frames.clear();
        self.next_frame = 0;
        self.dependencies = 0;
        self.uses = 0;
        self.answers.clear();
        self.proofs.clear();
    }

    pub fn enter(&mut self) {
        self.frames.push(CoinductiveFrame {
            id: self.next_frame,
            dependents: Vec::new(),
        });
        self.next_frame += 1;
    }

    pub fn leave(&mut self) {
        self.frames.pop();
    }

    fn deepest(dependencies: u128) -> usize {
        (u128::BITS - 1 - dependencies.leading_zeros()) as usize
    }

    pub fn reusable(&self, goal: &Goal, auto_path: impl FnOnce(usize) -> bool) -> Option<u128> {
        let CoinductiveProof {
            dependencies,
            frame,
        } = self.proofs[*self.answers.get(goal)?];
        if dependencies == 0 {
            return Some(0);
        }
        // A frame identifies its exact active prefix. Coinduction requires
        // every edge from the first assumption to the new consumer to be auto.
        (self.frames.get(Self::deepest(dependencies)).map(|f| f.id) == Some(frame)
            && auto_path(dependencies.trailing_zeros() as usize))
        .then_some(dependencies)
    }

    pub fn use_dependencies(&mut self, dependencies: u128) {
        if dependencies != 0 {
            self.dependencies |= dependencies;
            self.uses = self.uses.wrapping_add(1);
        }
    }

    pub fn uses(&self) -> u32 {
        self.uses
    }

    pub fn begin_proof(&mut self) -> u128 {
        std::mem::take(&mut self.dependencies)
    }

    pub fn end_proof(&mut self, parent: u128) -> u128 {
        // Discharge the hypotheses introduced by this proof itself.
        let mask = 1_u128
            .checked_shl(self.frames.len() as u32)
            .map_or(u128::MAX, |first_local| first_local - 1);
        let dependencies = self.dependencies & mask;
        self.dependencies = parent | dependencies;
        dependencies
    }

    pub fn remember(&mut self, goal: Goal, dependencies: u128) {
        let index = *self.answers.entry(goal).or_insert_with(|| {
            let index = self.proofs.len();
            self.proofs.push(CoinductiveProof::default());
            index
        });
        self.store_proof(index, dependencies);
    }

    fn store_proof(&mut self, index: usize, dependencies: u128) {
        let previous = self.proofs[index];
        let frame = if dependencies == 0 {
            0
        } else {
            let frame = &mut self.frames[Self::deepest(dependencies)];
            if previous.dependencies == 0 || previous.frame != frame.id {
                frame.dependents.push(index);
            }
            frame.id
        };
        self.proofs[index] = CoinductiveProof {
            dependencies,
            frame,
        };
    }

    /// A completed proof discharges its frame from cached subproofs. Replace
    /// that hypothesis with the active ancestors the proof still needs.
    /// Call only after proving the frame without untracked cuts or effects.
    pub fn discharge(&mut self) {
        let depth = self.frames.len() - 1;
        let frame = &mut self.frames[depth];
        let frame_id = frame.id;
        let dependents = std::mem::take(&mut frame.dependents);
        if dependents.is_empty() {
            return;
        }
        let own = 1_u128 << depth;
        let outer = self.dependencies & (own - 1);
        for index in dependents {
            let proof = self.proofs[index];
            if proof.frame == frame_id && proof.dependencies & own != 0 {
                self.store_proof(index, (proof.dependencies ^ own) | outer);
            }
        }
    }
}

struct ProofPath<'a> {
    stack: &'a mut Vec<Predicate>,
    memo: CoinductiveMemo<Predicate>,
}

impl<'a> ProofPath<'a> {
    fn new(stack: &'a mut Vec<Predicate>) -> Self {
        let mut memo = CoinductiveMemo::default();
        for _ in 0..stack.len() {
            memo.enter();
        }
        Self { stack, memo }
    }

    fn push(&mut self, goal: Predicate) {
        self.stack.push(goal);
        self.memo.enter();
    }

    fn pop(&mut self) {
        self.stack.pop();
        self.memo.leave();
    }

    fn reusable_dependencies(&self, items: &ItemTree, goal: Predicate) -> Option<u128> {
        self.memo.reusable(&goal, |first| {
            self.stack[first..]
                .iter()
                .all(|p| is_auto_trait(items, p.trait_ref.trait_))
        })
    }
}

impl<'a> RigidSolver<'a> {
    /// Build a context from elaborated caller memberships, their equalities,
    /// and the parameters without an implicit Sized bound. The inputs must
    /// remain fixed while this context is used.
    pub fn new(
        items: &'a ItemTree,
        sigs: &'a Signatures,
        memberships: &'a [Predicate],
        projections: &'a [Projection],
        unsized_params: &'a [bool],
    ) -> Self {
        Self {
            items,
            sigs,
            env: memberships
                .iter()
                .map(|&p| Self::normalize_predicate(items, sigs, projections, p))
                .collect(),
            memberships,
            abstract_outputs: &[],
            projections,
            unsized_params,
            depth: std::cell::Cell::new(0),
            bound_matching: BoundMatching::Normalized,
            normalizations: Default::default(),
            memberships_proven: Default::default(),
            proof_cuts: std::cell::Cell::new(0),
            overflowed: std::cell::Cell::new(false),
            running: std::cell::Cell::new(0),
            exhausted: std::cell::Cell::new(false),
            normalizing: Default::default(),
        }
    }

    /// Validate projection inputs written in a bound before using normalized
    /// facts from other bounds. Value signatures and bodies use the ordinary
    /// context, but these declaration inputs require original memberships.
    pub fn original_memberships_only(mut self) -> Self {
        self.bound_matching = BoundMatching::Original;
        self.normalizations.get_mut().clear();
        self.memberships_proven.get_mut().clear();
        self
    }

    /// Infer a matching header's output-only parameters from caller evidence.
    /// This is a candidate, not proof that its conditions hold.
    fn match_impl(&self, imp: ImplId, goal: Predicate) -> Option<Vec<Ty>> {
        if self
            .sigs
            .impl_projections
            .get(imp)
            .is_none_or(|p| p.is_empty())
            && self.sigs.impls.get(imp).is_none_or(|ty| !ty.has_aliases())
            && self
                .sigs
                .impl_traits
                .get(imp)
                .is_none_or(|tr| !tr.args.iter().any(|ty| ty.has_aliases()))
        {
            match_impl(self.items, self.sigs, imp, goal)
        } else {
            match_impl_with_bindings(
                self.items,
                self.sigs,
                imp,
                goal,
                true,
                |binds| {
                    bind_by_projections_with(self.sigs, imp, binds, |alias, _| {
                        let ty = self.normalize_ty(alias, None);
                        // An abstract output is still a rigid type when its owner
                        // membership is independently known by the caller.
                        if let TyKind::Alias(output) = ty.kind()
                            && !in_env(self.sigs, self.memberships, alias_predicate(output))
                        {
                            return None;
                        }
                        Some(ty)
                    })
                },
                |ty| self.normalize_ty(ty, None),
            )
        }
    }

    /// Find an erased candidate, retaining ordinary selection priority. A
    /// caller must still prove its conditions, including lifetime obligations.
    /// Unknown output parameters are represented by `Ty::ERROR`.
    pub fn candidate(&self, goal: Predicate) -> Option<(ImplId, Vec<Ty>)> {
        let mut headers =
            self.sigs
                .impl_index
                .impls_for(self.items, goal.trait_ref.trait_, goal.self_ty);
        let first = headers.next()?;
        let Some(second) = headers.next() else {
            // With one possible header, checking its erased bounds cannot
            // change the candidate. The caller proves those bounds with
            // the actual lifetime arguments.
            return self.match_impl(first, goal).map(|args| (first, args));
        };
        if let Some((imp, _)) = select_impl(self.items, self.sigs, goal) {
            // Retain selection priority, but rebind output-only parameters in
            // this caller context rather than keeping erased placeholder args.
            return self.match_impl(imp, goal).map(|args| (imp, args));
        }
        let mut candidates = [first, second]
            .into_iter()
            .chain(headers)
            .filter_map(|imp| self.match_impl(imp, goal).map(|args| (imp, args)));
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    }

    /// Select an impl only after proving all substituted type requirements.
    /// Lifetime relationships still require the region checker's proof.
    pub fn select_impl(&self, goal: Predicate) -> Option<(ImplId, Vec<Ty>)> {
        self.select(goal, &mut ProofPath::new(&mut Vec::new()))
    }

    fn caller_normalize(
        items: &ItemTree,
        sigs: &Signatures,
        projections: &[Projection],
        ty: Ty,
        guard: Option<AliasTy>,
    ) -> Ty {
        let mut normalizer = Normalizer {
            items,
            sigs,
            env: projections,
            caller_only: true,
            impl_proof: None,
            done: rustc_hash::FxHashMap::default(),
            active: guard.map(Ty::alias).into_iter().collect(),
            cut: false,
        };
        normalizer.go(ty, 0)
    }

    /// Keep outputs owned by method-local assumptions abstract, even when
    /// their substituted receiver also has a globally definite impl.
    pub fn with_abstract_outputs(mut self, memberships: &'a [Predicate]) -> Self {
        self.abstract_outputs = memberships;
        self.memberships_proven.get_mut().clear();
        self
    }

    pub fn normalize_ty(&self, ty: Ty, guard: Option<AliasTy>) -> Ty {
        self.run(ty, || self.normalize_running(ty, guard))
    }

    /// The answer of `query`, one of this context's, or `exhausted` once the
    /// query it is part of reached the recursion limit.
    fn run<R>(&self, exhausted: R, query: impl FnOnce() -> R) -> R {
        if self.exhausted.get() {
            return exhausted;
        }
        let outer = self.running.get();
        self.running.set(outer + 1);
        let answer = query();
        self.running.set(outer);
        if outer == 0 {
            self.exhausted.set(false);
        }
        answer
    }

    fn normalize_running(&self, ty: Ty, guard: Option<AliasTy>) -> Ty {
        let key = (ty, guard);
        if let Some(&known) = self.normalizations.borrow().get(&key) {
            return known;
        }
        if !self.normalizing.borrow_mut().insert(key) {
            self.proof_cuts.set(self.proof_cuts.get().wrapping_add(1));
            return ty;
        }
        let cuts = self.proof_cuts.get();
        let mut normalizer = Normalizer {
            items: self.items,
            sigs: self.sigs,
            env: self.projections,
            caller_only: true,
            impl_proof: Some(self),
            done: rustc_hash::FxHashMap::default(),
            active: guard.map(Ty::alias).into_iter().collect(),
            cut: false,
        };
        let result = normalizer.go(ty, 0);
        self.normalizing.borrow_mut().remove(&key);
        // A cut answer depends on its recursive caller. Reuse only completed
        // normalizations from this immutable proof context.
        if self.proof_cuts.get() == cuts {
            self.normalizations.borrow_mut().insert(key, result);
        }
        result
    }

    /// Normalize a body type with its caller's bounds and reveal its opaques.
    pub fn normalize_revealed(&self, ty: Ty) -> Ty {
        normalize_and_reveal(self.sigs, ty, |ty| self.normalize_ty(ty, None))
    }

    pub fn normalize_rhs(&self, p: Projection) -> Ty {
        self.normalize_ty(p.ty, Some(p.alias))
    }

    fn normalize_predicate(
        items: &ItemTree,
        sigs: &Signatures,
        projections: &[Projection],
        p: Predicate,
    ) -> Predicate {
        caller::map_predicate(p, |ty| {
            Self::caller_normalize(items, sigs, projections, ty, None)
        })
    }

    /// Normalize a predicate's inputs in this proof's caller environment.
    pub fn normalize_goal(&self, p: Predicate) -> Predicate {
        caller::map_predicate(p, |ty| self.normalize_ty(ty, None))
    }

    /// Evaluate one root requirement without leaking recursion status to the
    /// next query made in this immutable caller context.
    pub fn evaluate(&self, goal: Predicate) -> Evaluation {
        let outer = self.overflowed.replace(false);
        let proven = self.holds(goal, &mut Vec::new());
        let overflowed = self.overflowed.replace(outer);
        Evaluation::from_proof(proven, overflowed)
    }

    fn record_cut(&self) {
        self.proof_cuts.set(self.proof_cuts.get().wrapping_add(1));
    }

    fn record_overflow(&self) {
        self.record_cut();
        self.overflowed.set(true);
    }

    fn exhaust(&self) {
        self.record_overflow();
        self.exhausted.set(true);
    }

    pub fn holds(&self, goal: Predicate, stack: &mut Vec<Predicate>) -> bool {
        self.holds_at(goal, &mut ProofPath::new(stack))
    }

    fn holds_at(&self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        self.run(false, || self.holds_running(goal, path))
    }

    fn holds_running(&self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        if in_env(self.sigs, self.memberships, goal)
            || is_builtin_trait(self.items, goal.trait_ref.trait_, goal.self_ty)
            || (self.items.traits[goal.trait_ref.trait_].lang == Some(sym::sized)
                && !crate::maybe_unsized(
                    self.items,
                    self.sigs,
                    goal.self_ty,
                    self.unsized_params,
                    self.memberships,
                ))
            || matches!(fn_goal(self.items, goal.trait_ref.trait_, goal.self_ty),
                Some(ClosureGoal::Fn(_, params)) if goal.trait_ref.args.first() == Some(&params))
        {
            return true;
        }
        if caller::matches(self.memberships, goal, self.bound_matching, |p| {
            self.normalize_goal(p)
        }) {
            return true;
        }
        if let Some((start, coinductive)) = auto_cycle(self.items, goal, path.stack) {
            self.proof_cuts.set(self.proof_cuts.get().wrapping_add(1));
            if coinductive && start < RIGID_RECURSION_LIMIT {
                path.memo.use_dependencies(1 << start);
            } else if !coinductive {
                self.overflowed.set(true);
            }
            return coinductive;
        }
        if path.stack.len() >= RIGID_RECURSION_LIMIT {
            self.exhaust();
            return false;
        }
        if let Some(&known) = self.memberships_proven.borrow().get(&goal) {
            return known;
        }
        if let Some(dependencies) = path.reusable_dependencies(self.items, goal) {
            if dependencies == 0 {
                // A complete proof, which holds outside this path too.
                self.memberships_proven.borrow_mut().insert(goal, true);
                return true;
            }
            self.proof_cuts.set(self.proof_cuts.get().wrapping_add(1));
            path.memo.use_dependencies(dependencies);
            return true;
        }
        let cuts = self.proof_cuts.get();
        let coinductive_uses = path.memo.uses();
        let parent_dependencies = path.memo.begin_proof();
        path.push(goal);
        let proven = self.prove_membership(goal, path);
        let cuts = self.proof_cuts.get().wrapping_sub(cuts);
        let coinductive_cuts = path.memo.uses().wrapping_sub(coinductive_uses);
        if proven && cuts == coinductive_cuts {
            path.memo.discharge();
        }
        path.pop();
        let dependencies = path.memo.end_proof(parent_dependencies);
        if cuts == 0 || (proven && cuts == coinductive_cuts) {
            if dependencies == 0 {
                self.memberships_proven.borrow_mut().insert(goal, proven);
            } else {
                path.memo.remember(goal, dependencies);
            }
        }
        proven
    }

    fn prove_membership(&self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        if let TyKind::Closure(_, args) = goal.self_ty.kind() {
            match closure_goal(self.items, goal.trait_ref.trait_, args) {
                ClosureGoal::Fn(kind, params) => {
                    return ClosureArgs::split(args)
                        .closure_kind()
                        .is_some_and(|actual| actual <= kind)
                        && goal.trait_ref.args.first() == Some(&params);
                }
                ClosureGoal::Upvars(types) => {
                    return types.iter().all(|&self_ty| {
                        self.holds_at(
                            Predicate {
                                self_ty,
                                trait_ref: goal.trait_ref,
                            },
                            path,
                        )
                    });
                }
                ClosureGoal::No => {}
            }
        }
        if let Some(owner) = declared_alias_bound(self.sigs, goal, |bounds| {
            caller::matches(bounds, goal, self.bound_matching, |p| {
                Self::normalize_predicate(self.items, self.sigs, self.projections, p)
            })
        }) && self.holds_at(owner, path)
        {
            return true;
        }
        if self.select_in_frame(goal, path).is_some() {
            return true;
        }
        let Some(nested) = auto_trait_requirements(self.items, self.sigs, goal) else {
            return false;
        };
        nested.into_iter().all(|p| {
            let p = self.normalize_goal(p);
            self.holds_at(p, path)
        })
    }

    fn select(&self, goal: Predicate, path: &mut ProofPath<'_>) -> Option<(ImplId, Vec<Ty>)> {
        if path.stack.contains(&goal) {
            self.record_overflow();
            return None;
        }
        if path.stack.len() >= RIGID_RECURSION_LIMIT {
            self.exhaust();
            return None;
        }
        path.push(goal);
        let result = self.select_in_frame(goal, path);
        path.pop();
        result
    }

    fn select_in_frame(
        &self,
        goal: Predicate,
        path: &mut ProofPath<'_>,
    ) -> Option<(ImplId, Vec<Ty>)> {
        // Normalizing an associated requirement can re-enter selection with a
        // fresh goal stack. Bound that path as well as membership recursion.
        let depth = self.depth.get();
        if depth as usize >= RIGID_RECURSION_LIMIT {
            self.exhaust();
            return None;
        }
        self.depth.set(depth + 1);
        let result = self.run(None, || self.select_candidates(goal, path));
        self.depth.set(depth);
        result
    }

    fn select_candidates(
        &self,
        goal: Predicate,
        path: &mut ProofPath<'_>,
    ) -> Option<(ImplId, Vec<Ty>)> {
        let mut found = None;
        for imp in self
            .sigs
            .impl_index
            .matching(self.items, goal.trait_ref.trait_, goal.self_ty)
        {
            let args = self.match_impl(imp, goal);
            let Some(args) = args else { continue };
            if args.iter().any(|&ty| has_error(ty))
                || self.items.impls[imp]
                    .generics
                    .params
                    .iter()
                    .zip(&args)
                    .any(|(param, &ty)| {
                        !param.maybe_unsized
                            && crate::maybe_unsized(
                                self.items,
                                self.sigs,
                                ty,
                                self.unsized_params,
                                self.memberships,
                            )
                    })
            {
                continue;
            }
            let memberships = self.sigs.impl_predicates.get(imp).into_iter().flatten();
            if !memberships.copied().all(|p| {
                let p = p.subst(&args);
                let p = self.normalize_goal(p);
                !has_error(p.self_ty)
                    && !p.trait_ref.args.iter().any(|&ty| has_error(ty))
                    && self.holds_at(p, path)
            }) {
                continue;
            }
            let equalities = self.sigs.impl_projections.get(imp).into_iter().flatten();
            if !equalities.copied().all(|p| {
                let p = p.subst(&args);
                // A substituted equality such as B::Item = A::Item is
                // already proven when A and B are the same iterator. Guarding
                // its RHS would otherwise hide declaration normalization.
                if p.is_tautology() {
                    return true;
                }
                // This candidate's equality is not in the caller environment.
                // Both sides can use independent definitions of a repeated
                // projection, such as Once<T>::Item inside a nested Chain.
                let lhs = self.normalize_ty(Ty::alias(p.alias), None);
                let rhs = self.normalize_ty(p.ty, None);
                !has_error(lhs) && !has_error(rhs) && lhs == rhs
            }) {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some((imp, args));
        }
        found
    }
}

/// What the bounds of an associated item's owner say associated types
/// are: as written, then what their traits imply.
pub fn owner_projections(
    items: &ItemTree,
    sigs: &Signatures,
    owner: Option<Owner>,
) -> Vec<Projection> {
    let mut out: Vec<Projection> = match owner {
        Some(Owner::Impl(imp)) => sigs
            .impl_projections
            .get(imp)
            .into_iter()
            .flatten()
            .copied()
            .collect(),
        Some(Owner::Trait(t)) => sigs
            .trait_projections
            .get(t)
            .into_iter()
            .flatten()
            .copied()
            .collect(),
        None => Vec::new(),
    };
    out.extend(implied_projections(
        sigs,
        &elaborate(sigs, &owner_predicates(items, sigs, owner)),
    ));
    out
}

/// The associated types the bounds of `function` and its block bind,
/// as written: what a call must show.
pub fn declared_projections(
    items: &ItemTree,
    sigs: &Signatures,
    function: FunctionId,
) -> Vec<Projection> {
    let mut out = Vec::new();
    match items.functions[function].owner {
        Some(Owner::Impl(imp)) => {
            out.extend(
                sigs.impl_projections
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        Some(Owner::Trait(t)) => {
            out.extend(sigs.trait_projections.get(t).into_iter().flatten().copied());
        }
        None => {}
    }
    out.extend(
        sigs.fn_projections
            .get(function)
            .into_iter()
            .flatten()
            .copied(),
    );
    out
}

/// `predicates` with the supertraits and associated supertrait bounds each implies, without
/// repeats. The bounds of their associated types (`type Out: Bound;`) are
/// left to [`alias_bounds`], as rustc leaves them: `type Inner: Tr;`
/// would go on forever, and nested ones multiply.
pub fn elaborate(sigs: &Signatures, predicates: &[Predicate]) -> Vec<Predicate> {
    // Bounds without supertraits are common. Preserve first-occurrence order
    // without allocating a traversal stack or a set for a short input.
    if predicates.len() <= 8
        && predicates.iter().all(|p| {
            sigs.traits.get(p.trait_ref.trait_).is_none_or(|sig| {
                sig.supertraits.is_empty() && sig.projected_supertraits.is_empty()
            })
        })
    {
        let mut out = Vec::with_capacity(predicates.len());
        for &p in predicates {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        return out;
    }
    let mut out: Vec<Predicate> = Vec::new();
    let mut seen = rustc_hash::FxHashSet::default();
    // Repeating a trait on the current path is an invalid supertrait cycle,
    // even when substitution keeps changing its arguments. Full-predicate
    // deduplication alone cannot stop `trait A<T>: A<(T, T)>`. Keep other
    // paths independent: a diamond can imply the same trait with different
    // arguments. The cycle checker reports the source diagnostic separately.
    let mut active = rustc_hash::FxHashSet::default();
    let mut stack: Vec<_> = predicates.iter().rev().map(|&p| (p, false)).collect();
    while let Some((p, exiting)) = stack.pop() {
        if exiting {
            active.remove(&p.trait_ref.trait_);
            continue;
        }
        if active.contains(&p.trait_ref.trait_) || !seen.insert(p) {
            continue;
        }
        out.push(p);
        let Some(sig) = sigs.traits.get(p.trait_ref.trait_) else {
            continue;
        };
        if sig.supertraits.is_empty() && sig.projected_supertraits.is_empty() {
            continue;
        }
        active.insert(p.trait_ref.trait_);
        stack.push((p, true));
        let count = 1 + p.trait_ref.args.len();
        let mut short = [Ty::ERROR; 16];
        let mut long = Vec::new();
        let args = if count <= short.len() {
            short[0] = p.self_ty;
            short[1..count].copy_from_slice(p.trait_ref.args);
            &short[..count]
        } else {
            long.reserve(count);
            long.push(p.self_ty);
            long.extend_from_slice(p.trait_ref.args);
            &long
        };
        for sup in sig.projected_supertraits.iter().rev() {
            stack.push((sup.subst(args), false));
        }
        for sup in sig.supertraits.iter().rev() {
            stack.push((sup.subst(args).with_self(p.self_ty), false));
        }
    }
    out
}

/// Associated-name lookup in a trait impl may use its substituted
/// supertraits. These are lookup candidates, not declaration assumptions.
pub fn associated_self_bounds(
    sigs: &Signatures,
    trait_ref: Option<TraitRef>,
    self_ty: Option<Ty>,
) -> Vec<Predicate> {
    match (trait_ref, self_ty) {
        (Some(trait_ref), Some(self_ty)) => elaborate(sigs, &[trait_ref.with_self(self_ty)]),
        _ => Vec::new(),
    }
}

/// Concrete inherited definitions in the current impl's type namespace.
/// Their lifetime tables are rebased separately by region signature resolution.
pub fn associated_self_types(
    items: &ItemTree,
    sigs: &Signatures,
    candidates: &[Predicate],
    proof: Option<&RigidSolver<'_>>,
) -> Vec<(TraitRef, Symbol, Ty)> {
    let mut out = Vec::new();
    for &goal in candidates.iter().skip(1) {
        let associated = items.traits[goal.trait_ref.trait_]
            .types
            .iter()
            .filter(|ty| ty.generics.params.is_empty() && ty.generics.lifetimes.is_empty());
        // An inherited trait with no usable associated types cannot add
        // anything to the type namespace. Its impl still gets checked where
        // the trait obligation is required.
        if associated.clone().next().is_none() {
            continue;
        }
        // Conditional definitions need independent caller evidence. An
        // explicit caller membership still owns its abstract output.
        let selected = select_definite_impl(items, sigs, goal).or_else(|| {
            let proof = proof?;
            if in_env(sigs, proof.memberships, goal) {
                return None;
            }
            proof.select_impl(goal)
        });
        let Some((imp, args)) = selected else {
            continue;
        };
        for associated in associated {
            if let Some(ty) = impl_type(sigs, imp, associated.name) {
                out.push((goal.trait_ref, associated.name, ty.subst(&args)));
            }
        }
    }
    out
}

/// The bounds associated type `ty` has by its trait, elaborated, where
/// `env` says its `Self` implements the trait: `<T as Tr>::Out: Bound`
/// from `type Out: Bound;` in `Tr`, given `T: Tr`. None for other types.
pub fn alias_bounds(sigs: &Signatures, env: &[Predicate], ty: Ty) -> Vec<Predicate> {
    if let TyKind::Opaque(opaque) = ty.kind() {
        return opaque_bounds(sigs, opaque);
    }
    if let TyKind::Dynamic(d) = ty.kind() {
        return dyn_bounds(sigs, ty, d);
    }
    let TyKind::Alias(alias) = ty.kind() else {
        return Vec::new();
    };
    let mut root = alias.self_ty();
    while let TyKind::Alias(owner) = root.kind() {
        root = owner.self_ty();
    }
    let mut bounds = match root.kind() {
        TyKind::Opaque(opaque) => opaque_bounds(sigs, opaque)
            .into_iter()
            .filter(|predicate| predicate.self_ty == ty)
            .collect(),
        _ => Vec::new(),
    };
    let Some(sig) = sigs.traits.get(alias.trait_) else {
        return bounds;
    };
    if !sig.type_bounds.iter().any(|&(name, _)| name == alias.name)
        || !in_env(sigs, env, alias_predicate(alias))
    {
        return bounds;
    }
    let declared: Vec<Predicate> = sig
        .type_bounds
        .iter()
        .filter(|&&(name, _)| name == alias.name)
        .map(|&(_, bound)| bound.subst(&alias.template_args()).with_self(ty))
        .collect();
    bounds.extend(elaborate(sigs, &declared));
    bounds
}

/// Whether `env`, elaborated bounds, has `goal`, or the bounds of its
/// `Self`'s trait do if that is an associated type.
pub fn in_env(sigs: &Signatures, env: &[Predicate], goal: Predicate) -> bool {
    env.contains(&goal)
        || (matches!(
            goal.self_ty.kind(),
            TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Dynamic(_)
        ) && alias_bounds(sigs, env, goal.self_ty).contains(&goal))
}

// A declared output bound is usable only after independently proving that
// the projection's receiver implements its owning trait.
fn declared_alias_bound(
    sigs: &Signatures,
    goal: Predicate,
    matches: impl FnOnce(&[Predicate]) -> bool,
) -> Option<Predicate> {
    let TyKind::Alias(alias) = goal.self_ty.kind() else {
        return None;
    };
    let owner = alias_predicate(alias);
    matches(&alias_bounds(sigs, &[owner], goal.self_ty)).then_some(owner)
}

/// What trait object `ty`, `d`, implements: its trait, with its
/// supertraits.
pub fn dyn_bounds(sigs: &Signatures, ty: Ty, d: crate::DynTy) -> Vec<Predicate> {
    let mut bounds = elaborate(sigs, &[dyn_principal(ty, d)]);
    bounds.extend(d.auto_traits.iter().map(|&trait_ref| Predicate {
        self_ty: ty,
        trait_ref,
    }));
    bounds
}

/// `ty: Tr<A>` for trait object `ty`, `d`, `dyn Tr<A>`.
pub fn dyn_principal(ty: Ty, d: crate::DynTy) -> Predicate {
    Predicate {
        self_ty: ty,
        trait_ref: TraitRef {
            trait_: d.trait_,
            name: d.name,
            args: d.args,
        },
    }
}

/// What trait object `ty`, `d`, says the associated types of its
/// trait and supertraits are, and what their traits imply.
pub fn dyn_projections(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    d: crate::DynTy,
) -> Vec<Projection> {
    let bounds = dyn_bounds(sigs, ty, d);
    let mut out = Vec::new();
    for p in &bounds {
        for ((&owner, &name), &assoc) in d.assoc_traits.iter().zip(d.assoc_names).zip(d.assoc_tys) {
            if owner != p.trait_ref.trait_ {
                continue;
            }
            out.push(Projection {
                alias: alias_of(items, p.trait_ref, ty, name),
                ty: assoc,
            });
        }
    }
    out.extend(implied_projections(sigs, &bounds));
    out
}

/// The bounds of `opaque`, with their supertraits: all that is known of
/// it outside its function's body, as rustc's item bounds of an opaque
/// type are.
pub fn opaque_bounds(sigs: &Signatures, opaque: OpaqueTy) -> Vec<Predicate> {
    let Some(sig) = opaque_sig(sigs, opaque) else {
        return Vec::new();
    };
    let args = opaque_args(opaque);
    let bounds: Vec<Predicate> = sig.predicates.iter().map(|p| p.subst(&args)).collect();
    elaborate(sigs, &bounds)
}

/// What the bounds of `opaque` say its associated types are
/// (`impl Iterator<Item = u32>`), and what their traits say.
pub fn opaque_projections(sigs: &Signatures, opaque: OpaqueTy) -> Vec<Projection> {
    let Some(sig) = opaque_sig(sigs, opaque) else {
        return Vec::new();
    };
    let args = opaque_args(opaque);
    let mut out: Vec<Projection> = sig.projections.iter().map(|p| p.subst(&args)).collect();
    out.extend(implied_projections(sigs, &opaque_bounds(sigs, opaque)));
    out
}

fn opaque_sig(sigs: &Signatures, opaque: OpaqueTy) -> Option<&crate::OpaqueSig> {
    sigs.opaques
        .get(opaque.function)?
        .get(opaque.index as usize)
}

/// What an opaque type's bounds are substituted with: its arguments,
/// then itself.
pub fn opaque_args(opaque: OpaqueTy) -> Vec<Ty> {
    let mut args = opaque.args.to_vec();
    args.push(Ty::opaque(opaque));
    args
}

/// `ty` with each opaque type replaced by its hidden type, as far as
/// [`Signatures::hidden`] has them: what code generation sees.
pub fn reveal(sigs: &Signatures, ty: Ty) -> Ty {
    reveal_at(sigs, ty, 0)
}

/// `ty`, in `function`'s signature, with the function's own opaque
/// types replaced by their hidden types, and no others: the types its
/// body has.
pub fn reveal_own(sigs: &Signatures, function: FunctionId, ty: Ty) -> Ty {
    if !ty.has_opaques() {
        return ty;
    }
    ty.map_opaques(&mut |o| match sigs.hidden.get(&(o.function, o.index)) {
        Some(&hidden) if o.function == function => hidden.subst(o.args),
        _ => Ty::opaque(o),
    })
}

fn reveal_at(sigs: &Signatures, ty: Ty, depth: u32) -> Ty {
    if !ty.has_opaques() || depth > TYPE_RECURSION_LIMIT {
        return ty;
    }
    ty.map_opaques(&mut |o| match sigs.hidden.get(&(o.function, o.index)) {
        Some(&hidden) => reveal_at(sigs, hidden.subst(o.args), depth + 1),
        None => Ty::opaque(o),
    })
}

/// `Self: Tr` for `<Self as Tr>::Out`.
pub fn alias_predicate(alias: AliasTy) -> Predicate {
    Predicate {
        self_ty: alias.args[0],
        trait_ref: TraitRef {
            trait_: alias.trait_,
            name: alias.trait_name,
            args: Ty::list(&alias.args[1..]),
        },
    }
}

/// Obligations for selecting this occurrence of an associated family.
/// These are requirements on callers, never new assumptions about its owner.
pub fn family_requirements(items: &ItemTree, sigs: &Signatures, alias: AliasTy) -> Bounds {
    let Some(family) = sigs
        .traits
        .get(alias.trait_)
        .and_then(|signature| {
            signature
                .families
                .iter()
                .find(|(name, _)| *name == alias.name)
        })
        .map(|(_, family)| family)
    else {
        return Bounds::default();
    };
    let args = alias.template_args();
    let mut requirements = Bounds {
        predicates: family
            .predicates
            .iter()
            .map(|predicate| predicate.subst(&args))
            .collect(),
        projections: family
            .projections
            .iter()
            .map(|projection| projection.subst(&args))
            .collect(),
    };
    if let Some(&sized) = items.lang_traits.get(&sym::sized)
        && let Some(declaration) = items.traits[alias.trait_]
            .types
            .iter()
            .find(|ty| ty.name == alias.name)
    {
        for (parameter, &argument) in declaration.generics.params.iter().zip(alias.family_args) {
            if !parameter.is_const() && !parameter.maybe_unsized {
                requirements.predicates.push(Predicate {
                    self_ty: argument,
                    trait_ref: TraitRef {
                        trait_: sized,
                        name: items.traits[sized].name,
                        args: &[],
                    },
                });
            }
        }
    }
    requirements
}

/// What associated types of associated type `alias` are by its trait's
/// declaration: `<T::N as Add>::Output == i32` for `T::N` from
/// `type N: Add<Output = i32>;`, and what its bounds' traits say.
pub fn alias_projections(sigs: &Signatures, alias: AliasTy) -> Vec<Projection> {
    let Some(sig) = sigs.traits.get(alias.trait_) else {
        return Vec::new();
    };
    let ty = Ty::alias(alias);
    let mut out: Vec<Projection> = sig
        .implied
        .iter()
        .map(|q| q.subst(&alias.template_args()))
        .filter(|q| q.alias.args[0] == ty)
        .collect();
    let bounds: Vec<Predicate> = sig
        .type_bounds
        .iter()
        .filter(|&&(name, _)| name == alias.name)
        .map(|&(_, bound)| bound.subst(&alias.template_args()).with_self(ty))
        .collect();
    out.extend(implied_projections(sigs, &elaborate(sigs, &bounds)));
    out
}

/// What the associated types in `env`, elaborated bounds, are by what
/// their traits say: `T::N as Add>::Output == i32` from `T: Num` with
/// `type N: Add<Output = i32>;` in `Num`.
pub fn implied_projections(sigs: &Signatures, env: &[Predicate]) -> Vec<Projection> {
    let mut out = Vec::new();
    let mut associated = Vec::new();
    for p in env {
        let Some(sig) = sigs.traits.get(p.trait_ref.trait_) else {
            continue;
        };
        if sig.implied.is_empty() {
            continue;
        }
        let args: Vec<Ty> = std::iter::once(p.self_ty)
            .chain(p.trait_ref.args.iter().copied())
            .collect();
        for q in sig
            .implied
            .iter()
            .filter(|q| {
                // Own family type/const parameters are not bound by membership
                // alone. Instantiate these equalities at alias_projections instead.
                crate::max_param(Ty::alias(q.alias)).max(crate::max_param(q.ty))
                    <= args.len() as u32
            })
            .map(|q| q.subst(&args))
        {
            // An explicit bound on an associated type, including its
            // supertraits, decides normalization before the type's
            // declaration bounds. For `T: H, T::Part: Q`, Q's
            // `Self: P<A = u8>` precedes H's `Part: P<A = u16>`.
            // Keep both equalities: predicate deduplication does not
            // discharge projection obligations at calls or impls.
            if q.alias.args[0] == p.self_ty {
                out.push(q);
            } else {
                associated.push(q);
            }
        }
    }
    out.extend(associated);
    out
}

/// Binds the parameters in `pattern` (an `impl` block's header, in terms
/// of its parameters) so that it is `ty`: whether it can be. Other
/// parameters in `ty` are rigid types.
pub fn match_ty(pattern: Ty, ty: Ty, binds: &mut [Option<Ty>]) -> bool {
    if pattern == ty && !pattern.has_params() {
        return true;
    }
    match (pattern.kind(), ty.kind()) {
        (TyKind::Param(p), _) => match binds.get(p.index as usize) {
            Some(Some(bound)) => *bound == ty,
            Some(None) => {
                binds[p.index as usize] = Some(ty);
                true
            }
            None => pattern == ty,
        },
        (TyKind::Error, _) | (_, TyKind::Error) => true,
        (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) => {
            a == b && xs.iter().zip(ys).all(|(&x, &y)| match_ty(x, y, binds))
        }
        (TyKind::Dynamic(a), TyKind::Dynamic(b)) => {
            a.trait_ == b.trait_
                && a.auto_traits == b.auto_traits
                && a.assoc_traits == b.assoc_traits
                && a.assoc_names == b.assoc_names
                && a.args.len() == b.args.len()
                && a.assoc_tys.len() == b.assoc_tys.len()
                && match (a.quantified, b.quantified) {
                    (Some(x), Some(y)) => match_ty(x, y, binds),
                    (None, None) => true,
                    _ => false,
                }
                && a.args
                    .iter()
                    .chain(a.assoc_tys)
                    .zip(b.args.iter().chain(b.assoc_tys))
                    .all(|(&a, &b)| match_ty(a, b, binds))
        }
        (TyKind::Closure(a, xs), TyKind::Closure(b, ys)) => {
            a == b && xs.iter().zip(ys).all(|(&x, &y)| match_ty(x, y, binds))
        }
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| match_ty(x, y, binds))
        }
        (TyKind::Ref(m, x), TyKind::Ref(n, y)) | (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y)) => {
            m == n && match_ty(x, y, binds)
        }
        (TyKind::Array(x, m), TyKind::Array(y, n)) => {
            match_ty(m, n, binds) && match_ty(x, y, binds)
        }
        (TyKind::Slice(x), TyKind::Slice(y)) => match_ty(x, y, binds),
        (TyKind::FnPtr(x), TyKind::FnPtr(y)) => {
            x.is_variadic == y.is_variadic
                && x.is_unsafe == y.is_unsafe
                && x.abi == y.abi
                && x.inputs_output.len() == y.inputs_output.len()
                && (x.inputs_output.iter().zip(y.inputs_output))
                    .all(|(&a, &b)| match_ty(a, b, binds))
        }
        (TyKind::Alias(a), TyKind::Alias(b)) => {
            a.trait_ == b.trait_
                && a.name == b.name
                && a.owner_lifetimes == b.owner_lifetimes
                && a.family_lifetimes == b.family_lifetimes
                && a.args.len() == b.args.len()
                && a.family_args.len() == b.family_args.len()
                && a.args
                    .iter()
                    .chain(a.family_args)
                    .zip(b.args.iter().chain(b.family_args))
                    .all(|(&x, &y)| match_ty(x, y, binds))
        }
        (TyKind::Opaque(a), TyKind::Opaque(b)) => {
            (a.function, a.index) == (b.function, b.index)
                && a.args
                    .iter()
                    .zip(b.args)
                    .all(|(&x, &y)| match_ty(x, y, binds))
        }
        _ => pattern == ty,
    }
}

/// What `impl` block `imp` says its associated type `name` is, in terms
/// of its parameters.
pub fn impl_type(sigs: &Signatures, imp: ImplId, name: Symbol) -> Option<Ty> {
    let types = sigs.impl_types.get(imp)?;
    types.iter().find(|(n, _)| *n == name).map(|&(_, ty)| ty)
}

/// Apply family arguments only after selecting and instantiating the impl header.
pub fn instantiate_impl_type(
    sigs: &Signatures,
    imp: ImplId,
    alias: AliasTy,
    impl_args: &[Ty],
) -> Option<Ty> {
    let ty = impl_type(sigs, imp, alias.name)?;
    if let Some(specification) = sigs
        .impl_families
        .get(imp)
        .and_then(|families| families.iter().find(|(name, _)| *name == alias.name))
        .map(|(_, signature)| signature)
    {
        if specification.owner_params as usize != impl_args.len()
            || specification.lifetimes != alias.family_lifetimes
            || specification.params.len() != alias.family_args.len()
        {
            return None;
        }
    } else if alias.family_lifetimes != 0 || !alias.family_args.is_empty() {
        return None;
    }
    let args: Vec<_> = impl_args.iter().chain(alias.family_args).copied().collect();
    Some(ty.subst(&args))
}

/// `ty` with each associated type replaced by what it is, where that is
/// known: from `env`, the bounds in scope, or from the `impl` block for
/// its types. The others stay, as types of their own.
pub fn normalize(items: &ItemTree, sigs: &Signatures, env: &[Projection], ty: Ty) -> Ty {
    if !ty.has_aliases_or_opaques() {
        return ty;
    }
    // A fresh normalizer can still be part of an ongoing selection's proof.
    if SELECTION.with_borrow(|s| !s.active.is_empty()) {
        return normalize_uncached(items, sigs, env, ty);
    }
    crate::query_cache::normalize(items, sigs, env, ty)
}
/// Normalize a body type without replacing a caller-owned abstract output
/// through a merely possible blanket impl. Explicit output equalities win.
pub fn normalize_with_memberships(
    items: &ItemTree,
    sigs: &Signatures,
    projections: &[Projection],
    memberships: &[Predicate],
    ty: Ty,
) -> Ty {
    normalize_with_memberships_in(items, sigs, projections, memberships, &[], ty)
}

/// [`normalize_with_memberships`] with the caller's `?Sized` parameter table.
pub fn normalize_with_memberships_in(
    items: &ItemTree,
    sigs: &Signatures,
    projections: &[Projection],
    memberships: &[Predicate],
    unsized_params: &[bool],
    ty: Ty,
) -> Ty {
    struct Protect<'a> {
        items: &'a ItemTree,
        sigs: &'a Signatures,
        memberships: &'a [Predicate],
        unsized_params: &'a [bool],
        env: Vec<Projection>,
        seen: rustc_hash::FxHashSet<Ty>,
    }
    impl Protect<'_> {
        fn visit(&mut self, ty: Ty, depth: u32) {
            if depth > 32 || !self.seen.insert(ty) {
                return;
            }
            if let TyKind::Alias(alias) = ty.kind() {
                let goal = alias_predicate(alias);
                if let Some(projection) = self.env.iter().find(|p| p.alias == alias).copied() {
                    self.visit(projection.ty, depth + 1);
                } else if let Some(projection) = match alias.args[0].kind() {
                    TyKind::Alias(owner) => alias_projections(self.sigs, owner),
                    TyKind::Opaque(owner) => opaque_projections(self.sigs, owner),
                    _ => Vec::new(),
                }
                .into_iter()
                .find(|projection| projection.alias == alias)
                {
                    self.visit(projection.ty, depth + 1);
                } else if self.memberships.contains(&goal)
                    && select_definite_impl_in(self.items, self.sigs, goal, self.unsized_params)
                        .is_none()
                {
                    self.env.push(Projection { alias, ty });
                } else if let Some((imp, args)) = select_impl(self.items, self.sigs, goal)
                    && let Some(value) = instantiate_impl_type(self.sigs, imp, alias, &args)
                {
                    // A wrapper's output can forward to a caller-owned output.
                    // Discover it before the ordinary cached normalizer visits
                    // the selected RHS without this membership environment.
                    self.visit(value, depth + 1);
                }
            }
            for child in ty.children() {
                self.visit(child, depth + 1);
            }
        }
    }
    if !ty.has_aliases() || memberships.is_empty() {
        return normalize(items, sigs, projections, ty);
    }
    let memberships = elaborate(sigs, memberships);
    let memberships = memberships.as_slice();
    let mut protect = Protect {
        items,
        sigs,
        memberships,
        unsized_params,
        env: projections.to_vec(),
        seen: rustc_hash::FxHashSet::default(),
    };
    protect.visit(ty, 0);
    // Normalization also visits explicit equality RHSs. Preserve the same
    // caller-owned outputs reached through those substitutions, rather than
    // selecting a stronger blanket impl only on the indirect path.
    for projection in projections {
        protect.visit(projection.ty, 0);
    }
    let env = protect.env;
    let proof = RigidSolver::new(items, sigs, memberships, &env, unsized_params);
    let mut normalizer = Normalizer {
        items,
        sigs,
        env: &env,
        caller_only: false,
        impl_proof: Some(&proof),
        done: rustc_hash::FxHashMap::default(),
        active: Vec::new(),
        cut: false,
    };
    normalizer.go(ty, 0)
}

pub(crate) fn normalize_uncached(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Projection],
    ty: Ty,
) -> Ty {
    if !ty.has_aliases() && !ty.has_opaques() {
        return ty;
    }
    let mut normalizer = Normalizer {
        items,
        sigs,
        env,
        caller_only: false,
        impl_proof: None,
        done: rustc_hash::FxHashMap::default(),
        active: Vec::new(),
        cut: false,
    };
    normalizer.go(ty, 0)
}

/// Normalize a constraint's right side without proving it from the very
/// projection being constrained. A recursive reference to that projection
/// stays rigid instead of taking the first competing equality in `env`.
pub fn normalize_projection_rhs(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Projection],
    projection: Projection,
) -> Ty {
    let mut normalizer = Normalizer {
        items,
        sigs,
        env,
        caller_only: false,
        impl_proof: None,
        done: rustc_hash::FxHashMap::default(),
        active: vec![Ty::alias(projection.alias)],
        cut: false,
    };
    normalizer.go(projection.ty, 0)
}

/// One [`normalize`]: what each type it met normalizes to, as aliases
/// recur in what they normalize to (`<T as Tr>::A` in an `impl` block's
/// `type B`), which would otherwise be normalized again each time.
struct Normalizer<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    env: &'a [Projection],
    /// Signature impl evidence must not normalize through possible impls.
    caller_only: bool,
    impl_proof: Option<&'a RigidSolver<'a>>,
    done: rustc_hash::FxHashMap<Ty, Ty>,
    /// The aliases being normalized: one met again within its own
    /// normalization is a cycle, and stays as it is.
    active: Vec<Ty>,
    /// Whether a cycle or depth limit cut occurred within the current frame.
    cut: bool,
}

/// Find the implementation type at one opaque position in a trait return.
/// Matching the surrounding constructors prevents confusing distinct tuple or
/// generic argument positions when a method has several opaque outputs.
pub fn opaque_return_type(declared: Ty, actual: Ty, index: u32) -> Option<Ty> {
    if let TyKind::Opaque(opaque) = declared.kind() {
        return (opaque.index == index).then_some(actual);
    }
    if !crate::fn_regions::same_shape(
        declared.map_children(|_| Ty::ERROR),
        actual.map_children(|_| Ty::ERROR),
    ) {
        return None;
    }
    declared
        .children()
        .zip(actual.children())
        .find_map(|(declared, actual)| opaque_return_type(declared, actual, index))
}

impl Normalizer<'_> {
    fn go(&mut self, ty: Ty, depth: u32) -> Ty {
        if !ty.has_aliases_or_opaques() {
            return ty;
        }
        if depth > TYPE_RECURSION_LIMIT || self.active.contains(&ty) {
            self.cut = true;
            if let Some(proof) = self.impl_proof {
                proof.record_cut();
            }
            return ty;
        }
        if let Some(&done) = self.done.get(&ty) {
            return done;
        }
        let outer_cut = std::mem::replace(&mut self.cut, false);
        self.active.push(ty);
        let normalized = self.normalize(ty, depth);
        self.active.pop();
        if !self.cut {
            self.done.insert(ty, normalized);
        }
        self.cut |= outer_cut;
        normalized
    }

    fn normalize(&mut self, ty: Ty, depth: u32) -> Ty {
        let (items, sigs) = (self.items, self.sigs);
        match ty.kind() {
            TyKind::Opaque(opaque) => {
                let args = crate::ty::map_list(opaque.args, |arg| self.go(arg, depth + 1));
                let opaque = OpaqueTy { args, ..opaque };
                if !self.caller_only
                    && matches!(
                        items.functions[opaque.function].owner,
                        Some(Owner::Trait(_))
                    )
                {
                    let target = resolve_instance(
                        items,
                        sigs,
                        Instance {
                            function: opaque.function,
                            args,
                        },
                    );
                    if target.function != opaque.function
                        && let Some(signature) = sigs.fns.get(target.function)
                        && let Some(output) = opaque_return_type(
                            sigs.fns[opaque.function].ret.subst(args),
                            signature.ret.subst(target.args),
                            opaque.index,
                        )
                    {
                        return self.go(output, depth + 1);
                    }
                }
                Ty::opaque(opaque)
            }
            TyKind::Alias(alias) => {
                let alias = alias.map_args(|a| self.go(a, depth + 1));
                let args = alias.args;
                if let Some(p) = self.env.iter().find(|p| p.alias == alias) {
                    return self.go(p.ty, depth + 1);
                }
                // Input normalization can change an environment key too,
                // e.g. P<<W<T> as Select>::Out> and P<T>. Normalize only
                // its inputs, never the constrained projection itself.
                let env = self.env;
                for p in env {
                    if p.alias.trait_ == alias.trait_
                        && p.alias.name == alias.name
                        && p.ty != Ty::alias(p.alias)
                        && p.alias.map_args(|ty| self.go(ty, depth + 1)) == alias
                    {
                        return self.go(p.ty, depth + 1);
                    }
                }
                if let Some(ret) = closure_output(items, alias) {
                    return self.go(ret, depth + 1);
                }
                // Object equalities are part of the type itself, not an
                // implementation selected using speculative conditions.
                if let TyKind::Dynamic(d) = args[0].kind()
                    && let Some(p) = dyn_projections(self.items, sigs, args[0], d)
                        .into_iter()
                        .find(|p| p.alias == alias)
                {
                    return self.go(p.ty, depth + 1);
                }
                if let TyKind::Alias(outer) = args[0].kind()
                    && let Some(p) = alias_projections(sigs, outer)
                        .into_iter()
                        .find(|p| p.alias == alias)
                {
                    return self.go(p.ty, depth + 1);
                }
                let goal = alias_predicate(alias);
                if let TyKind::Opaque(opaque) = args[0].kind() {
                    if let Some(p) = opaque_projections(sigs, opaque)
                        .into_iter()
                        .find(|p| p.alias == alias)
                    {
                        return self.go(p.ty, depth + 1);
                    }
                    // An opaque's membership supplies an abstract output
                    // unless its declaration fixes that output. A blanket
                    // impl cannot use the same membership to rewrite it.
                    if opaque_bounds(sigs, opaque).contains(&goal) {
                        return Ty::alias(alias);
                    }
                }
                if self.caller_only {
                    if let Some(proof) = self.impl_proof
                        && !in_env(sigs, proof.abstract_outputs, goal)
                        // Conditional impls cannot specialize a caller-owned
                        // output. Globally definite impls retain their RHS.
                        && (!in_env(sigs, &proof.env, goal)
                            || select_definite_impl_in(items, sigs, goal, proof.unsized_params)
                                .is_some())
                        && let Some((imp, args)) = proof.select_impl(goal)
                        && let Some(ty) = instantiate_impl_type(sigs, imp, alias, &args)
                    {
                        return self.go(ty, depth + 1);
                    }
                    return Ty::alias(alias);
                }
                if let Some((imp, impl_args)) = self
                    .impl_proof
                    .and_then(|proof| proof.select_impl(goal))
                    .or_else(|| select_impl(items, sigs, goal))
                    && let Some(t) = instantiate_impl_type(sigs, imp, alias, &impl_args)
                {
                    return self.go(t, depth + 1);
                }
                Ty::alias(alias)
            }
            TyKind::Array(t, len) => Ty::array_of(self.go(t, depth + 1), len),
            _ => ty.map_children(|t| self.go(t, depth + 1)),
        }
    }
}

/// The signature of `function` with generic arguments `args`, its
/// associated types normalized: an instance's, for code generation.
pub fn instance_sig(
    items: &ItemTree,
    sigs: &Signatures,
    function: FunctionId,
    args: &[Ty],
) -> crate::FnSig {
    let sig = &sigs[function];
    crate::FnSig {
        params: sig
            .params
            .iter()
            .map(|&p| instance_ty(items, sigs, p, args))
            .collect(),
        ret: instance_ty(items, sigs, sig.ret, args),
    }
}

/// `ty` with generic arguments `args` substituted and its associated
/// types normalized: a type of an instance, for code generation.
pub fn instance_ty(items: &ItemTree, sigs: &Signatures, ty: Ty, args: &[Ty]) -> Ty {
    normalize_revealed(items, sigs, &[], ty.subst(args))
}

/// Normalize projections and reveal hidden types, including projections that
/// become resolvable only after an opaque receiver is revealed.
pub fn normalize_revealed(items: &ItemTree, sigs: &Signatures, env: &[Projection], ty: Ty) -> Ty {
    normalize_and_reveal(sigs, ty, |ty| normalize(items, sigs, env, ty))
}

fn normalize_and_reveal(sigs: &Signatures, mut ty: Ty, normalize: impl Fn(Ty) -> Ty) -> Ty {
    if !ty.has_aliases_or_opaques() {
        return ty;
    }
    for _ in 0..=64 {
        let normalized = normalize(ty);
        let revealed = reveal(sigs, normalized);
        if revealed == normalized {
            return normalized;
        }
        // Revealing a receiver can select a trait impl whose return has
        // another hidden type. Normalize and reveal again in that case.
        ty = revealed;
    }
    ty
}

/// The `impl` block for `goal` and its generic arguments: the only one
/// whose header matches and whose bounds can hold, as rustc's selection
/// and winnowing find it (`impl<'a, T> IntoIterator for &'a [T]` rather
/// than the blanket one for iterators); `None` where none or several
/// can, which leaves an associated type of it unnormalized.
///
/// Bounds on generic parameters (and associated types) may hold where
/// the bounds in scope say so, which this does not know, so a block
/// whose failing bounds are all on them can still be the one, for a type
/// whose own shape picks it (`impl<'a, T: Copy> IntoIterator for &'a
/// Bag<T>` for `&Bag<T>`). Not for a parameter itself, though: a bound
/// in scope on it decides rather than a blanket block (`<U as
/// IntoIterator>::IntoIter` for `U: IntoIterator` is not `U`), so there
/// a block's bounds must hold whatever the bounds in scope.
pub fn select_impl(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
) -> Option<(ImplId, Vec<Ty>)> {
    selection(items, sigs, goal).map(|s| (s.implementation, s.args))
}

/// Only an impl whose conditions are proved can define an associated output.
/// The ordinary selector also returns unique possible impls for inference.
pub fn select_definite_impl(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
) -> Option<(ImplId, Vec<Ty>)> {
    selection(items, sigs, goal)
        .filter(|s| s.definite)
        .map(|s| (s.implementation, s.args))
}

/// [`select_definite_impl`] with the caller's `?Sized` parameter table so
/// implicitly-`Sized` caller parameters can satisfy a blanket impl's `Sized`
/// bound without assuming `?Sized` parameters are `Sized`.
pub fn select_definite_impl_in(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
    unsized_params: &[bool],
) -> Option<(ImplId, Vec<Ty>)> {
    if let Some(found) = select_definite_impl(items, sigs, goal) {
        return Some(found);
    }
    if unsized_params.is_empty()
        || (!goal.self_ty.has_params() && !goal.trait_ref.args.iter().any(|ty| ty.has_params()))
    {
        return None;
    }
    let entered = SELECTION.with_borrow_mut(|s| {
        let depth = s.active.len();
        if depth > SELECTION_RECURSION_LIMIT {
            s.limited = true;
            return Err(());
        }
        if let Some(start) = s.active.iter().position(|p| *p == goal) {
            s.cut = s.cut.min(start);
            return Err(());
        }
        Ok((
            depth,
            std::mem::replace(&mut s.cut, usize::MAX),
            std::mem::take(&mut s.limited),
        ))
    });
    let Ok((depth, outer_cut, outer_limited)) = entered else {
        return None;
    };
    let guard = Selecting;
    let chosen = select_uncached_in(items, sigs, goal, unsized_params);
    std::mem::forget(guard);
    SELECTION.with_borrow_mut(|s| {
        s.active.pop();
        s.cut = s.cut.min(outer_cut);
        s.limited |= outer_limited;
        if depth == 0 {
            s.forget();
        }
    });
    chosen
        .filter(|s| s.definite)
        .map(|s| (s.implementation, s.args))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectedImpl {
    implementation: ImplId,
    args: Vec<Ty>,
    definite: bool,
}

fn selection(items: &ItemTree, sigs: &Signatures, goal: Predicate) -> Option<SelectedImpl> {
    // Cached answers must not skip recursive cycle/depth checks or their cuts.
    if SELECTION.with_borrow(|s| !s.active.is_empty()) {
        return select_impl_uncached(items, sigs, goal);
    }
    crate::query_cache::select(items, sigs, goal)
}
pub(crate) fn select_impl_uncached(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
) -> Option<SelectedImpl> {
    // Judging bounds normalizes their associated types, which selects
    // blocks again. A repeated goal cannot establish an inductive proof;
    // growing goals retain the depth limit.
    let sigs_id = std::ptr::from_ref(sigs) as usize;
    let entered = SELECTION.with_borrow_mut(|s| {
        let depth = s.active.len();
        if depth == 0 {
            s.sigs = sigs_id;
        }
        if depth > SELECTION_RECURSION_LIMIT {
            s.limited = true;
            return Err(None);
        }
        if let Some(start) = s.active.iter().position(|p| *p == goal) {
            s.cut = s.cut.min(start);
            return Err(None);
        }
        let remember = s.sigs == sigs_id;
        if remember && let Some(known) = s.memo.get(&goal) {
            return Err(known.clone());
        }
        // Searching again from here could not go any deeper.
        if remember
            && let Some((known_at, known)) = s.limited_memo.get(&goal)
            && *known_at <= depth
        {
            let known = known.clone();
            s.limited = true;
            return Err(known);
        }
        let outer = (
            std::mem::replace(&mut s.cut, usize::MAX),
            std::mem::take(&mut s.limited),
        );
        Ok((depth, remember, outer))
    });
    let (depth, remember, (outer_cut, outer_limited)) = match entered {
        Ok(entered) => entered,
        Err(known) => return known,
    };
    let guard = Selecting;
    let chosen = select_uncached(items, sigs, goal);
    std::mem::forget(guard);
    SELECTION.with_borrow_mut(|s| {
        s.active.pop();
        // An answer that a cycle through a goal below this one cut
        // depends on the goals being selected, not on `goal` alone. The
        // outermost goal is not asked again.
        if remember && s.cut >= depth && depth > 0 {
            if s.limited {
                s.limited_memo.insert(goal, (depth, chosen.clone()));
            } else {
                s.memo.insert(goal, chosen.clone());
            }
        }
        s.cut = s.cut.min(outer_cut);
        s.limited |= outer_limited;
        if depth == 0 {
            s.forget();
        }
    });
    chosen
}

/// The goals [`select_impl`] is selecting a block for, outermost first,
/// and the answers it found meanwhile. Answers do not outlive the
/// outermost selection: `Signatures` grows between them.
struct Selection {
    active: Vec<Predicate>,
    /// The lowest index in `active` that a cycle cut at since the innermost
    /// selection started.
    cut: usize,
    /// Whether the depth limit cut since the innermost selection started.
    limited: bool,
    memo: rustc_hash::FxHashMap<Predicate, Option<SelectedImpl>>,
    /// Answers that the depth limit cut, with the depth they were asked at.
    limited_memo: rustc_hash::FxHashMap<Predicate, (usize, Option<SelectedImpl>)>,
    /// The `Signatures` the outermost selection is in, by address; a
    /// nested one in others (none so far) neither reads nor writes `memo`.
    sigs: usize,
}

impl Selection {
    /// Drops what the outermost selection found.
    fn forget(&mut self) {
        self.limited = false;
        if !self.memo.is_empty() {
            self.memo.clear();
        }
        if !self.limited_memo.is_empty() {
            self.limited_memo.clear();
        }
    }
}

thread_local! {
    static SELECTION: std::cell::RefCell<Selection> = std::cell::RefCell::new(Selection {
        active: Vec::new(),
        cut: usize::MAX,
        limited: false,
        memo: rustc_hash::FxHashMap::default(),
        limited_memo: rustc_hash::FxHashMap::default(),
        sigs: 0,
    });
}

/// Resets [`SELECTION`] when a selection unwinds, so that a caught panic
/// leaves no goal behind as being selected.
struct Selecting;

impl Drop for Selecting {
    fn drop(&mut self) {
        SELECTION.with_borrow_mut(|s| {
            s.active.clear();
            s.forget();
            s.cut = usize::MAX;
        });
    }
}

fn select_uncached(items: &ItemTree, sigs: &Signatures, goal: Predicate) -> Option<SelectedImpl> {
    select_uncached_in(items, sigs, goal, &[])
}

fn select_uncached_in(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
    unsized_params: &[bool],
) -> Option<SelectedImpl> {
    // Header projections can re-enter selection before any bounds are
    // checked, so protect matching with the same cycle/depth guard.
    SELECTION.with_borrow_mut(|s| s.active.push(goal));
    let impls = sigs
        .impl_index
        .matching(items, goal.trait_ref.trait_, goal.self_ty);
    let mut found: Vec<(ImplId, Vec<Ty>)> = impls
        .filter_map(|imp| Some((imp, match_impl(items, sigs, imp, goal)?)))
        .collect();
    let rigid_self = is_rigid(goal.self_ty);
    // Selection needs only the number and index of eligible candidates.
    // Keep the header-matching and bounds-checking passes in their original
    // order: checking a bound can recursively select another impl.
    let (mut judged_count, mut definite_count) = (0, 0);
    let (mut judged_index, mut definite_index) = (0, 0);
    for (index, (imp, args)) in found.iter().enumerate() {
        if let Some(definite) = impl_bounds_in(items, sigs, *imp, args, unsized_params, 0) {
            judged_count += 1;
            judged_index = index;
            if definite {
                definite_count += 1;
                definite_index = index;
                if definite_count >= 2 {
                    return None;
                }
            }
        }
    }
    let chosen = if definite_count == 1 {
        definite_index
    } else if !rigid_self && definite_count == 0 && judged_count == 1 {
        judged_index
    } else {
        return None;
    };
    let (implementation, args) = found.swap_remove(chosen);
    Some(SelectedImpl {
        implementation,
        args,
        definite: definite_count == 1,
    })
}

/// A type that only the bounds in scope say anything about: a generic
/// parameter, an associated type of one, or one not inferred yet.
pub fn is_rigid(ty: Ty) -> bool {
    matches!(
        ty.kind(),
        TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Infer(_)
    )
}

/// Whether two normalized projection sides are definitely equal modulo
/// empty callable recipes and region-free pointer shapes with matching binders.
fn projection_equal(items: &ItemTree, actual: Ty, expected: Ty) -> bool {
    actual == expected
        || crate::fn_regions::same_type_with_empty_callable_recipes(items, actual, expected)
        || (crate::fn_regions::same_shape(actual, expected)
            && crate::fn_regions::same_binders(items, actual, expected))
}

/// Whether `ty` is definitely `Sized` (`Some(true)`), only possibly `Sized`
/// without a caller's `?Sized` table (`Some(false)`), or definitely unsized
/// (`None`).
fn global_sized_status_in(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    unsized_params: &[bool],
) -> Option<bool> {
    let mut tail = sigs.structural_tail(ty);
    for _ in 0..8 {
        if !tail.has_aliases_or_opaques() {
            break;
        }
        let normalized = normalize(items, sigs, &[], tail);
        let next = sigs.structural_tail(normalized);
        if next == tail {
            break;
        }
        tail = next;
    }
    match sigs.metadata(tail) {
        crate::metadata::Metadata::Thin => Some(true),
        crate::metadata::Metadata::Length | crate::metadata::Metadata::VTable => None,
        crate::metadata::Metadata::Generic(generic) => match generic.kind() {
            TyKind::Param(p) => match unsized_params.get(p.index as usize) {
                Some(&false) => Some(true),
                Some(&true) | None => Some(false),
            },
            TyKind::Alias(alias)
                if items.traits[alias.trait_]
                    .types
                    .iter()
                    .any(|t| t.name == alias.name && t.maybe_unsized) =>
            {
                Some(false)
            }
            _ => Some(true),
        },
    }
}

/// Whether the bounds of `imp`, with generic arguments `args`, hold:
/// `Some(true)` if they surely do, `Some(false)` if they may (where
/// bounds in scope would say), `None` if one cannot.
fn impl_bounds_in(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    args: &[Ty],
    unsized_params: &[bool],
    depth: u32,
) -> Option<bool> {
    if args.iter().any(|&ty| has_error(ty)) {
        return None;
    }
    let mut definite = true;
    for (param, &ty) in items.impls[imp].generics.params.iter().zip(args) {
        if !param.is_const() && !param.maybe_unsized {
            definite &= global_sized_status_in(items, sigs, ty, unsized_params)?;
        }
    }
    let preds = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
    for p in preds {
        definite &= may_hold_in(items, sigs, p.subst(args), unsized_params, depth + 1)?;
    }
    for p in sigs.impl_projections.get(imp).into_iter().flatten() {
        let p = p.subst(args);
        if p.is_tautology() {
            continue;
        }
        let actual = normalize(items, sigs, &[], Ty::alias(p.alias));
        let expected = normalize(items, sigs, &[], p.ty);
        if has_error(actual) || has_error(expected) {
            return None;
        }
        if projection_equal(items, actual, expected) {
            continue;
        }
        if !flux_ty_ir::overlap(actual, expected) {
            return None;
        }
        definite = false;
    }
    Some(definite)
}

/// Whether `p` holds without the bounds in scope, as [`impl_bounds`]
/// says: surely, if [`holds`] says so; perhaps, if it is about a type
/// only bounds in scope know (`T: Copy`), or about a type with generic
/// parameters in it that an `impl` block whose bounds may hold is for
/// (`&'a Bag<T>: IntoIterator` where `impl<'a, T: Copy> IntoIterator for
/// &'a Bag<T>`); not at all otherwise (`&Bag<T>: Iterator`).
fn may_hold_in(
    items: &ItemTree,
    sigs: &Signatures,
    p: Predicate,
    unsized_params: &[bool],
    depth: u32,
) -> Option<bool> {
    if items.traits[p.trait_ref.trait_].lang == Some(sym::sized) {
        return global_sized_status_in(items, sigs, p.self_ty, unsized_params);
    }
    // Without a caller's `?Sized` table, do not assume unknown `Param`s in `p`
    // are `Sized` when checking whether `p` definitely holds.
    let max_p = std::iter::once(p.self_ty)
        .chain(p.trait_ref.args.iter().copied())
        .map(crate::max_param)
        .max()
        .unwrap_or(0) as usize;
    let holds_definitely = if max_p == 0 {
        holds(items, sigs, &[], p)
    } else if !unsized_params.is_empty() && max_p <= unsized_params.len() {
        evaluate_in(items, sigs, &[], unsized_params, p) == Evaluation::Proven
    } else {
        let mut unsized_all = vec![true; max_p];
        for (slot, &known) in unsized_all.iter_mut().zip(unsized_params) {
            *slot = known;
        }
        evaluate_in(items, sigs, &[], &unsized_all, p) == Evaluation::Proven
    };
    if holds_definitely {
        return Some(true);
    }
    // A concrete header can contain associated outputs introduced by another
    // bound. Normalize those inputs after the direct proof, so generic and
    // recursive proofs do not eagerly expand every candidate's projections.
    let concrete = |ty: Ty| !ty.has_params() && !ty.has_infer() && !ty.has_opaques();
    if concrete(p.self_ty) && p.trait_ref.args.iter().copied().all(concrete) {
        let normalized = normalize_predicate(items, sigs, p);
        if normalized != p && holds(items, sigs, &[], normalized) {
            return Some(true);
        }
    }
    let open = |t: Ty| t.has_params() || t.has_aliases() || t.has_infer();
    if !open(p.self_ty) && !p.trait_ref.args.iter().any(|&a| open(a)) {
        return None;
    }
    if is_rigid(p.self_ty) || depth > MAY_HOLD_RECURSION_LIMIT {
        return Some(false);
    }
    if matches!(
        p.self_ty.kind(),
        TyKind::Closure(..) | TyKind::FnDef(_) | TyKind::FnPtr(_)
    ) {
        return Some(false);
    }
    let impls = sigs
        .impl_index
        .matching(items, p.trait_ref.trait_, p.self_ty);
    for imp in impls {
        let Some(args) = match_impl(items, sigs, imp, p) else {
            continue;
        };
        if impl_bounds_in(items, sigs, imp, &args, unsized_params, depth).is_some() {
            return Some(false);
        }
    }
    // A trait's bound on a parameter in the other arguments
    // (`i32: PartialEq<T>`) may hold where the bounds in scope say.
    p.trait_ref
        .args
        .iter()
        .any(|&a| is_rigid(a))
        .then_some(false)
}

/// The generic arguments for which `impl` block `imp`'s header is
/// `goal`, if there are any.
pub fn match_impl(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    goal: Predicate,
) -> Option<Vec<Ty>> {
    match_impl_sized(items, sigs, imp, goal, true)
}

/// [`match_impl`], checking that its parameters not bounded `?Sized`
/// are sized only if `sized`.
pub fn match_impl_sized(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    goal: Predicate,
    sized: bool,
) -> Option<Vec<Ty>> {
    crate::impl_headers::match_impl(items, sigs, imp, goal, sized)
}

pub(crate) fn match_impl_sized_uncached(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    goal: Predicate,
    sized: bool,
) -> Option<Vec<Ty>> {
    match_impl_with_bindings(
        items,
        sigs,
        imp,
        goal,
        sized,
        |binds| {
            bind_by_projections(items, sigs, imp, binds);
        },
        |ty| normalize(items, sigs, &[], ty),
    )
}

/// Match rigid inputs before inferring output-only parameters. Contextual
/// evidence must not enter the structural header cache.
fn match_impl_with_bindings(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    goal: Predicate,
    sized: bool,
    bind: impl FnOnce(&mut [Option<Ty>]),
    normalize: impl Fn(Ty) -> Ty,
) -> Option<Vec<Ty>> {
    let trait_ref = sigs.impl_traits.get(imp)?;
    if trait_ref.trait_ != goal.trait_ref.trait_ {
        return None;
    }
    let self_ty = *sigs.impls.get(imp)?;
    // An invalid declaration is diagnosed at its source. Its error types must
    // not act as wildcards that determine unrelated associated outputs.
    if self_ty.has_error() || trait_ref.args.iter().any(|ty| ty.has_error()) {
        return None;
    }
    // Most candidates are rejected. Do not allocate bindings just to reject
    // a short header; only successful matches need an owned argument list.
    let count = items.impls[imp].generics.len();
    let mut short = [None; 8];
    let mut long = Vec::new();
    let binds = if count <= short.len() {
        &mut short[..count]
    } else {
        long.resize(count, None);
        &mut long[..]
    };
    let mut deferred = Vec::new();
    if !match_impl_argument(self_ty, goal.self_ty, binds, &normalize, &mut deferred, 0) {
        return None;
    }
    for (&x, &y) in trait_ref.args.iter().zip(goal.trait_ref.args) {
        // Matching Self may already fix the input of a projection in a
        // trait argument (`A::Item` for `SmallVec<A>`). Normalize it using
        // those bindings before matching the remaining header.
        if !match_impl_argument(x, y, binds, &normalize, &mut deferred, 0) {
            return None;
        }
    }
    bind(binds);
    // Associated outputs are not injective. Match their inputs throughout the
    // header and bind output-only parameters before checking these equalities.
    let args: Vec<_> = binds.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
    if deferred.into_iter().any(|(pattern, actual)| {
        let pattern = pattern.subst(&args);
        pattern.has_error() || normalize(pattern) != normalize(actual)
    }) {
        return None;
    }
    // Its parameters are `Sized` unless bounded `?Sized`.
    let params = &items.impls[imp].generics.params;
    if sized
        && params.iter().zip(binds.iter()).any(|(p, b)| {
            !p.is_const()
                && !p.maybe_unsized
                && b.is_some_and(|ty| {
                    let mut tail = sigs.structural_tail(ty);
                    for _ in 0..8 {
                        if !tail.has_aliases_or_opaques() {
                            break;
                        }
                        let next = sigs.structural_tail(normalize(tail));
                        if next == tail {
                            break;
                        }
                        tail = next;
                    }
                    sigs.is_unsized(tail)
                })
        })
    {
        return None;
    }
    if !crate::fn_regions::same_binders(items, self_ty.subst(&args), goal.self_ty)
        || trait_ref
            .args
            .iter()
            .zip(goal.trait_ref.args)
            .any(|(&a, &b)| !crate::fn_regions::same_binders(items, a.subst(&args), b))
    {
        return None;
    }
    Some(args)
}

/// Match a trait argument without confusing the impl's parameters with the
/// caller's rigid parameters after normalizing a bound projection.
fn match_impl_argument(
    pattern: Ty,
    actual: Ty,
    binds: &mut [Option<Ty>],
    normalize: &impl Fn(Ty) -> Ty,
    deferred: &mut Vec<(Ty, Ty)>,
    depth: u32,
) -> bool {
    if depth > TYPE_RECURSION_LIMIT {
        return false;
    }
    if !pattern.has_aliases() {
        return match_ty(pattern, actual, binds);
    }
    fn bound(ty: Ty, binds: &[Option<Ty>]) -> bool {
        match ty.kind() {
            TyKind::Param(parameter) => binds
                .get(parameter.index as usize)
                .is_some_and(Option::is_some),
            _ => ty.children().all(|ty| bound(ty, binds)),
        }
    }
    if matches!(pattern.kind(), TyKind::Alias(_)) && bound(pattern, binds) {
        let args: Vec<_> = binds.iter().map(|ty| ty.unwrap_or(Ty::ERROR)).collect();
        let bound = pattern.subst(&args);
        if bound == actual {
            return true;
        }
        let normalized = normalize(bound);
        return normalized == actual;
    }
    if matches!(pattern.kind(), TyKind::Alias(_)) && !matches!(actual.kind(), TyKind::Alias(_)) {
        deferred.push((pattern, actual));
        return true;
    }
    let mut all = |left: &[Ty], right: &[Ty]| {
        left.len() == right.len()
            && left.iter().zip(right).all(|(&left, &right)| {
                match_impl_argument(left, right, binds, normalize, deferred, depth + 1)
            })
    };
    match (pattern.kind(), actual.kind()) {
        (TyKind::Adt(left, xs), TyKind::Adt(right, ys)) => left == right && all(xs, ys),
        (TyKind::Tuple(xs), TyKind::Tuple(ys)) => all(xs, ys),
        (TyKind::Ref(left, x), TyKind::Ref(right, y))
        | (TyKind::RawPtr(left, x), TyKind::RawPtr(right, y)) => {
            left == right && match_impl_argument(x, y, binds, normalize, deferred, depth + 1)
        }
        (TyKind::Slice(x), TyKind::Slice(y)) => {
            match_impl_argument(x, y, binds, normalize, deferred, depth + 1)
        }
        (TyKind::Array(x, n), TyKind::Array(y, m)) => {
            match_ty(n, m, binds)
                && match_impl_argument(x, y, binds, normalize, deferred, depth + 1)
        }
        _ => match_ty(pattern, actual, binds),
    }
}

/// The parameters of `impl` block `imp` that only its bounds' associated
/// types decide (`B` in `where F: FnMut(I::Item) -> B`), from what those
/// types are for the ones `binds` has.
pub(crate) fn bind_by_projections(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    binds: &mut [Option<Ty>],
) {
    bind_by_projections_with(sigs, imp, binds, |alias, _| {
        // This only constructs a candidate. An unresolved projection is a
        // valid argument, not an impl parameter in the caller's namespace.
        Some(normalize(items, sigs, &[], alias))
    });
}

fn bind_by_projections_with(
    sigs: &Signatures,
    imp: ImplId,
    binds: &mut [Option<Ty>],
    normalize: impl Fn(Ty, Projection) -> Option<Ty>,
) {
    let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
    if binds.iter().all(Option::is_some) || projections.is_empty() {
        return;
    }
    loop {
        let mut progress = false;
        for &p in projections {
            if !(0..binds.len())
                .any(|i| binds[i].is_none() && crate::constrains_param(p.ty, i as u32))
            {
                continue;
            }
            let known: Vec<Ty> = binds.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
            let alias = Ty::alias(p.alias).subst(&known);
            if has_error(alias) {
                continue;
            }
            // Caller parameters are rigid values of this substitution, never
            // the impl's still-unbound variables, even at the same index.
            let Some(ty) = normalize(alias, p) else {
                continue;
            };
            if has_error(ty) {
                continue;
            }
            let mut found = binds.to_vec();
            let normalize_ty = |ty| normalize(ty, p).unwrap_or(ty);
            let mut deferred = Vec::new();
            if !match_impl_argument(p.ty, ty, &mut found, &normalize_ty, &mut deferred, 0)
                || found == binds
            {
                continue;
            }
            if !deferred.is_empty() {
                let args: Vec<_> = found.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
                if deferred.into_iter().any(|(pattern, actual)| {
                    let pattern = pattern.subst(&args);
                    pattern.has_error() || normalize_ty(pattern) != normalize_ty(actual)
                }) {
                    continue;
                }
            }
            binds.copy_from_slice(&found);
            progress = true;
        }
        if !progress {
            return;
        }
    }
}

pub fn has_error(ty: Ty) -> bool {
    ty.has_error()
}

/// Whether `goal` holds given `env`, the elaborated bounds in scope, in
/// which generic parameters are rigid: from a bound, or from an `impl`
/// block whose own bounds hold.
pub fn holds(items: &ItemTree, sigs: &Signatures, env: &[Predicate], goal: Predicate) -> bool {
    evaluate(items, sigs, env, goal) == Evaluation::Proven
}

/// Evaluate a goal without caller projection equalities or a declaration's
/// unsized-parameter table. Use [`RigidSolver::evaluate`] for scoped proofs.
pub fn evaluate(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    goal: Predicate,
) -> Evaluation {
    evaluate_in(items, sigs, env, &[], goal)
}

/// Evaluate using a declaration's unsized-parameter table. Projection
/// normalization retains the ordinary, globally selected nominal definitions.
pub fn evaluate_in(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    unsized_params: &[bool],
    goal: Predicate,
) -> Evaluation {
    evaluate_with(
        items,
        sigs,
        env,
        unsized_params,
        goal,
        BoundMatching::Normalized,
    )
}

/// Evaluate a projection input without rewriting a parameter's written trait
/// arguments, while retaining its declaration's implicit Sized constraints.
pub fn evaluate_declaration_input(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    unsized_params: &[bool],
    goal: Predicate,
) -> Evaluation {
    evaluate_with(
        items,
        sigs,
        env,
        unsized_params,
        goal,
        BoundMatching::DeclarationInput,
    )
}

fn evaluate_with(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    unsized_params: &[bool],
    goal: Predicate,
    bound_matching: BoundMatching,
) -> Evaluation {
    let prove = || {
        let mut proof = Holds {
            items,
            sigs,
            env,
            unsized_params,
            memo: Default::default(),
            cut: usize::MAX,
            overflowed: false,
            bound_matching,
        };
        let proven = proof.holds_at(goal, &mut ProofPath::new(&mut Vec::new()));
        Evaluation::from_proof(proven, proof.overflowed)
    };
    if matches!(bound_matching, BoundMatching::Normalized)
        && SELECTION.with_borrow(|s| s.active.is_empty())
    {
        crate::query_cache::evaluate(items, sigs, env, unsized_params, goal, prove)
    } else {
        prove()
    }
}

/// Check a projection input without caller Sized information. Declaration
/// checks should use [`evaluate_declaration_input`] with their parameter table.
pub fn holds_declaration_input(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    goal: Predicate,
) -> bool {
    evaluate_declaration_input(items, sigs, env, &[], goal) == Evaluation::Proven
}

/// Auto-trait cycles are coinductive only while every edge in the cycle
/// remains an auto trait. Ordinary trait requirements stay inductive.
fn auto_cycle(items: &ItemTree, goal: Predicate, stack: &[Predicate]) -> Option<(usize, bool)> {
    let start = stack.iter().position(|p| *p == goal)?;
    Some((
        start,
        stack[start..]
            .iter()
            .all(|p| is_auto_trait(items, p.trait_ref.trait_)),
    ))
}

/// One [`holds`]: the goals it is proving, and the answers for those it
/// proved. Types are DAGs (`struct A(B, B)`), so a nested goal recurs
/// often; each is proved once.
struct Holds<'a> {
    unsized_params: &'a [bool],
    overflowed: bool,
    bound_matching: BoundMatching,
    items: &'a ItemTree,
    sigs: &'a Signatures,
    env: &'a [Predicate],
    /// Answers that can be used without assuming an active ancestor.
    memo: rustc_hash::FxHashMap<Predicate, bool>,
    /// The earliest active goal on which an inductive cycle depended.
    /// An untracked cut or a depth overflow uses zero.
    cut: usize,
}

impl Holds<'_> {
    fn holds_at(&mut self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        if let Some(&known) = self.memo.get(&goal) {
            return known;
        }
        if let Some(dependencies) = path.reusable_dependencies(self.items, goal)
            && !path.stack.contains(&goal)
        {
            path.memo.use_dependencies(dependencies);
            return true;
        }
        let parent_dependencies = path.memo.begin_proof();
        let coinductive_uses = path.memo.uses();
        let outer_cut = std::mem::replace(&mut self.cut, usize::MAX);
        let holds = self.prove(goal, path);
        let cut = self.cut;
        self.cut = cut.min(outer_cut);
        let dependencies = path.memo.end_proof(parent_dependencies);
        // A failed inductive proof can discharge cycles wholly within its
        // own search. Only cycles through an ancestor can change the result.
        let local_failure =
            !holds && !is_auto_trait(self.items, goal.trait_ref.trait_) && cut >= path.stack.len();
        if (cut == usize::MAX || local_failure) && (holds || coinductive_uses == path.memo.uses()) {
            if dependencies == 0 {
                self.memo.insert(goal, holds);
            } else {
                path.memo.remember(goal, dependencies);
            }
        }
        holds
    }

    fn prove(&mut self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        let (items, sigs, env) = (self.items, self.sigs, self.env);
        if goal.self_ty == Ty::ERROR || goal.trait_ref.args.contains(&Ty::ERROR) {
            return true;
        }
        if in_env(sigs, env, goal) {
            return true;
        }
        if caller::matches(env, goal, self.bound_matching, |p| {
            normalize_predicate(items, sigs, p)
        }) {
            return true;
        }
        if let Some((start, coinductive)) = auto_cycle(items, goal, path.stack) {
            if coinductive && start < u128::BITS as usize {
                path.memo.use_dependencies(1 << start);
            } else {
                self.cut = self.cut.min(if coinductive { 0 } else { start });
            }
            self.overflowed |= !coinductive;
            return coinductive;
        }
        if path.stack.len() > GLOBAL_RECURSION_LIMIT {
            self.cut = 0;
            self.overflowed = true;
            return false;
        }
        // One frame represents this hypothesis for the entire proof. Its
        // sibling subgoals may reuse proofs that depend on the same frame.
        path.push(goal);
        let result = self.prove_nested(goal, path);
        if result && self.cut == usize::MAX {
            path.memo.discharge();
        }
        path.pop();
        result
    }

    fn prove_nested(&mut self, goal: Predicate, path: &mut ProofPath<'_>) -> bool {
        let (items, sigs, env) = (self.items, self.sigs, self.env);
        if let Some(owner) = declared_alias_bound(sigs, goal, |bounds| bounds.contains(&goal))
            && self.holds_at(owner, path)
        {
            return true;
        }
        // A declaration's parameter table distinguishes implicit Sized from ?Sized.
        if items.traits[goal.trait_ref.trait_].lang == Some(sym::sized) {
            return !crate::maybe_unsized(items, sigs, goal.self_ty, self.unsized_params, env);
        }
        if is_builtin_trait(items, goal.trait_ref.trait_, goal.self_ty) {
            return true;
        }
        if let Some(found) = fn_goal(items, goal.trait_ref.trait_, goal.self_ty) {
            return match found {
                ClosureGoal::Fn(_, params) => goal.trait_ref.args.first() == Some(&params),
                _ => false,
            };
        }
        if let TyKind::Closure(_, args) = goal.self_ty.kind() {
            match closure_goal(items, goal.trait_ref.trait_, args) {
                ClosureGoal::Fn(kind, params) => {
                    return ClosureArgs::split(args)
                        .closure_kind()
                        .is_some_and(|k| k <= kind)
                        && goal.trait_ref.args.first() == Some(&params);
                }
                ClosureGoal::Upvars(upvars) => {
                    let trait_ref = goal.trait_ref;
                    return upvars.iter().all(|&ty| {
                        let upvar = Predicate {
                            self_ty: ty,
                            trait_ref,
                        };
                        self.holds_at(upvar, path)
                    });
                }
                // Other traits hold through blanket `impl` blocks, below.
                ClosureGoal::No => {}
            }
        }
        let mut impls = sigs
            .impl_index
            .matching(items, goal.trait_ref.trait_, goal.self_ty);
        let holds = impls.any(|imp| {
            let Some(args) = match_impl(items, sigs, imp, goal) else {
                return false;
            };
            if args.iter().any(|&ty| has_error(ty)) {
                return false;
            }
            if items.impls[imp]
                .generics
                .params
                .iter()
                .zip(&args)
                .any(|(param, &ty)| {
                    !param.is_const()
                        && !param.maybe_unsized
                        && crate::maybe_unsized(items, sigs, ty, self.unsized_params, env)
                })
            {
                return false;
            }
            let nested = sigs.impl_predicates.get(imp).into_iter().flatten();
            if !nested
                .copied()
                .all(|p| self.holds_at(normalize_predicate(items, sigs, p.subst(&args)), path))
            {
                return false;
            }
            let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
            if projections.is_empty() {
                return true;
            }
            let env_projs = if env.is_empty() {
                Vec::new()
            } else {
                implied_projections(sigs, env)
            };
            projections.iter().all(|p| {
                let p = p.subst(&args);
                if p.is_tautology() {
                    return true;
                }
                let actual = normalize(items, sigs, &env_projs, Ty::alias(p.alias));
                let expected = normalize(items, sigs, &env_projs, p.ty);
                !has_error(actual)
                    && !has_error(expected)
                    && projection_equal(items, actual, expected)
            })
        });
        if holds {
            return true;
        }
        let Some(nested) = auto_trait_requirements(items, sigs, goal) else {
            return false;
        };
        nested
            .into_iter()
            .all(|p| self.holds_at(normalize_predicate(items, sigs, p), path))
    }
}

/// Built-in auto traits, identified by core's lang items, never by name.
pub fn is_auto_trait(items: &ItemTree, t: TraitId) -> bool {
    matches!(
        items.traits[t].lang,
        Some(sym::send | sym::sync | sym::unpin | sym::unwind_safe | sym::ref_unwind_safe)
    )
}

/// Whether a Send/Sync/UnwindSafe/RefUnwindSafe goal needs a checked coroutine
/// storage witness. This is a deferral query, never evidence that the goal holds.
pub fn requires_coroutine_witness(items: &ItemTree, sigs: &Signatures, goal: Predicate) -> bool {
    let witness_auto = matches!(
        items.traits[goal.trait_ref.trait_].lang,
        Some(sym::send | sym::sync | sym::unwind_safe | sym::ref_unwind_safe)
    );
    if !witness_auto {
        return false;
    }
    let mut ty = goal.self_ty;
    for _ in 0..128 {
        match ty.kind() {
            TyKind::Adt(adt, args) if crate::is_lang(items, adt.strukt, sym::coroutine) => {
                return args.first().is_some_and(|closure| match closure.kind() {
                    TyKind::Closure(id, _) => !sigs.coroutine_witnesses.contains_key(&id),
                    _ => false,
                });
            }
            TyKind::Opaque(opaque) if items.functions[opaque.function].is_async => {
                let Some(hidden) = sigs.hidden.get(&(opaque.function, opaque.index)) else {
                    return true;
                };
                ty = hidden.subst(opaque.args);
            }
            _ => return false,
        }
    }
    true
}

/// Structural auto-trait obligations. Explicit impls replace structural
/// propagation for the entire ADT, including instantiations whose impl
/// bounds fail. Unknown parameters and raw pointers have no candidate.
/// Exact cycles are coinductive; growing instantiations retain depth limits.
pub fn auto_trait_requirements(
    items: &ItemTree,
    sigs: &Signatures,
    goal: Predicate,
) -> Option<Vec<Predicate>> {
    let t = goal.trait_ref.trait_;
    if !is_auto_trait(items, t) {
        return None;
    }
    let mut trait_ref = goal.trait_ref;
    let unwind_safe = items.traits[t].lang == Some(sym::unwind_safe);
    let ref_unwind_safe = items.traits[t].lang == Some(sym::ref_unwind_safe);
    let send_sync = matches!(items.traits[t].lang, Some(sym::send | sym::sync));
    let types = match goal.self_ty.kind() {
        TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::Bool
        | TyKind::Char
        | TyKind::Str
        | TyKind::Never
        | TyKind::CStr
        | TyKind::FnDef(_)
        | TyKind::FnPtr(_) => Vec::new(),
        TyKind::Ref(_, _) | TyKind::RawPtr(_, _) if items.traits[t].lang == Some(sym::unpin) => {
            Vec::new()
        }
        TyKind::Dynamic(object) if object.auto_traits.iter().any(|bound| bound.trait_ == t) => {
            Vec::new()
        }
        TyKind::Opaque(opaque)
            if !items.functions[opaque.function].is_async
                || send_sync
                || unwind_safe
                || ref_unwind_safe =>
        {
            let hidden = sigs
                .hidden
                .get(&(opaque.function, opaque.index))?
                .subst(opaque.args);
            if hidden == goal.self_ty || hidden.has_error() {
                return None;
            }
            vec![hidden]
        }
        TyKind::Tuple(types) => types.to_vec(),
        TyKind::Array(ty, _) | TyKind::Slice(ty) => vec![ty],
        TyKind::Ref(Mutability::Mut, _) if unwind_safe => return None,
        TyKind::Ref(_, ty) | TyKind::RawPtr(_, ty) if unwind_safe => {
            let shared = *items.lang_traits.get(&sym::ref_unwind_safe)?;
            trait_ref = TraitRef {
                trait_: shared,
                name: items.traits[shared].name,
                args: Ty::list(&[]),
            };
            vec![ty]
        }
        TyKind::Ref(_, ty) | TyKind::RawPtr(_, ty) if ref_unwind_safe => vec![ty],
        TyKind::Ref(m, ty) => {
            // &T: Send requires T: Sync; &mut T: Send requires T: Send.
            // Both reference kinds are Sync exactly when T is Sync.
            if m == Mutability::Not {
                let sync = *items.lang_traits.get(&sym::sync)?;
                trait_ref = TraitRef {
                    trait_: sync,
                    name: items.traits[sync].name,
                    args: Ty::list(&[]),
                };
            }
            vec![ty]
        }
        // Keep the tuple itself as an obligation: during inference it may
        // still be a variable, and must not look like an empty capture list.
        TyKind::Closure(_, args) => vec![ClosureArgs::split(args).upvars],
        TyKind::Adt(adt, args)
            if (send_sync || unwind_safe || ref_unwind_safe)
                && crate::is_lang(items, adt.strukt, sym::coroutine) =>
        {
            let TyKind::Closure(id, closure_args) = args.first()?.kind() else {
                return None;
            };
            let stored = sigs.coroutine_witnesses.get(&id)?;
            let closure = ClosureArgs::split(closure_args);
            let mut types: Vec<_> = stored.iter().map(|ty| ty.subst(closure.parent)).collect();
            // Captures exist before the first poll, even if no await is reached.
            types.push(closure.upvars);
            types
        }
        TyKind::Adt(adt, args) => {
            if sigs.impl_index.has_nominal_impl(t, adt.strukt) {
                return None;
            }
            if crate::is_lang(items, adt.strukt, sym::phantom_pinned)
                && items.traits[t].lang == Some(sym::unpin)
            {
                return None;
            }
            // The direct interior-mutability primitives are never structurally Sync.
            if (crate::is_lang(items, adt.strukt, sym::cell)
                || crate::is_lang(items, adt.strukt, sym::unsafe_cell))
                && items.traits[t].lang == Some(sym::sync)
            {
                return None;
            }
            // Cell stores T directly in this facade, but has UnsafeCell's
            // shared-mutation contract just like Rust's representation.
            if (crate::is_lang(items, adt.strukt, sym::unsafe_cell)
                || crate::is_lang(items, adt.strukt, sym::cell))
                && ref_unwind_safe
            {
                return None;
            }
            if crate::is_lang(items, adt.strukt, sym::phantom_data) {
                args.to_vec()
            } else {
                sigs.structs[adt.strukt]
                    .iter()
                    .map(|f| f.subst(args))
                    .collect()
            }
        }
        _ => return None,
    };
    Some(
        types
            .into_iter()
            .map(|self_ty| Predicate { self_ty, trait_ref })
            .collect(),
    )
}

/// `p` with the associated types of known types in it normalized.
pub fn normalize_predicate(items: &ItemTree, sigs: &Signatures, p: Predicate) -> Predicate {
    if !p.self_ty.has_aliases() && !p.trait_ref.args.iter().any(|a| a.has_aliases()) {
        return p;
    }
    caller::map_predicate(p, |ty| normalize(items, sigs, &[], ty))
}

/// Whether `ty: t` holds by the compiler's say, including `Copy` and
/// `Clone` for function items and pointers of every supported signature.
pub fn is_builtin_copy(items: &ItemTree, t: TraitId, ty: Ty) -> bool {
    let lang = items.traits[t].lang;
    match ty.kind() {
        // `!` is too, as rustc's `core` has it, which the hidden type
        // of a function that only calls itself is.
        TyKind::Ref(Mutability::Not, _) | TyKind::Never => {
            matches!(lang, Some(sym::copy | sym::clone))
        }
        // Cloning copies the value without calling it or relating its
        // signature's types or higher-ranked input lifetimes.
        TyKind::FnDef(_) | TyKind::FnPtr(_) => {
            matches!(lang, Some(sym::copy | sym::clone))
        }
        _ => false,
    }
}

/// Built-in trait implementations with no user impl body to select.
pub fn is_builtin_trait(items: &ItemTree, t: TraitId, ty: Ty) -> bool {
    is_builtin_copy(items, t, ty)
        || (matches!(ty.kind(), TyKind::FnPtr(_))
            && matches!(items.traits[t].lang, Some(sym::Debug | sym::fn_ptr_trait)))
}

/// Whether values of `ty` are copied rather than moved, given `env`, the
/// elaborated bounds in scope: those of types that implement `Copy`.
pub fn is_copy(items: &ItemTree, sigs: &Signatures, env: &[Predicate], ty: Ty) -> bool {
    is_copy_in(items, sigs, env, &[], ty)
}

/// [`is_copy`] with the caller's `?Sized` parameter table.
pub fn is_copy_in(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    unsized_params: &[bool],
    ty: Ty,
) -> bool {
    is_copy_in_env(items, sigs, env, &[], unsized_params, ty)
}

/// [`is_copy`] with both the caller's projection equalities and `?Sized` table.
pub fn is_copy_in_env(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    projections: &[Projection],
    unsized_params: &[bool],
    ty: Ty,
) -> bool {
    match ty.kind() {
        TyKind::Tuple(elements) => elements
            .iter()
            .all(|&t| is_copy_in_env(items, sigs, env, projections, unsized_params, t)),
        TyKind::Array(elem, _) => {
            is_copy_in_env(items, sigs, env, projections, unsized_params, elem)
        }
        TyKind::Slice(_) | TyKind::Str | TyKind::CStr | TyKind::Dynamic(_) => false,
        TyKind::Closure(_, args) => ClosureArgs::split(args)
            .upvar_types()
            .iter()
            .all(|&t| is_copy_in_env(items, sigs, env, projections, unsized_params, t)),
        TyKind::Ref(Mutability::Mut, _) => false,
        TyKind::Adt(..) | TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) => {
            let Some(&copy) = items.lang_traits.get(&sym::copy) else {
                return false;
            };
            let goal = Predicate {
                self_ty: ty,
                trait_ref: TraitRef {
                    trait_: copy,
                    name: items.traits[copy].name,
                    args: Ty::list(&[]),
                },
            };
            if evaluate_in(items, sigs, env, unsized_params, goal) == Evaluation::Proven {
                return true;
            }
            if !projections.is_empty() {
                return RigidSolver::new(items, sigs, env, projections, unsized_params)
                    .holds(goal, &mut Vec::new());
            }
            false
        }
        _ => true,
    }
}

/// What a goal on a closure's type needs, by its trait: its kind and
/// parameters for a `Fn`-family trait, its captured values' meeting it
/// for `Copy` and `Clone`; other traits it does not implement.
pub enum ClosureGoal {
    Fn(crate::ClosureKind, Ty),
    Upvars(&'static [Ty]),
    No,
}

/// What a goal on a function item or pointer type needs: a safe
/// function implements the `Fn`-family traits for its parameters.
pub fn fn_goal(items: &ItemTree, t: TraitId, ty: Ty) -> Option<ClosureGoal> {
    let sig = ty.fn_sig()?;
    let kind = crate::fn_trait_kind(items, t)?;
    if sig.is_unsafe
        || sig.is_variadic
        || sig.abi.is_c()
        || matches!(ty.kind(),TyKind::FnDef(def) if items.functions[def.function].target_features.is_some())
    {
        return Some(ClosureGoal::No);
    }
    Some(ClosureGoal::Fn(kind, Ty::tuple(sig.params())))
}

pub fn closure_goal(items: &ItemTree, t: TraitId, args: GenericArgs) -> ClosureGoal {
    let parts = ClosureArgs::split(args);
    if let Some(kind) = crate::fn_trait_kind(items, t) {
        return ClosureGoal::Fn(kind, parts.params());
    }
    // Copy and Clone each propagate through the captured values.
    match items.traits[t].lang {
        Some(sym::copy | sym::clone) => ClosureGoal::Upvars(parts.upvar_types()),
        _ => ClosureGoal::No,
    }
}

/// The built-in Copy trait reference.
pub fn copy_trait_ref(items: &ItemTree) -> Option<TraitRef> {
    let copy = *items.lang_traits.get(&sym::copy)?;
    Some(TraitRef {
        trait_: copy,
        name: items.traits[copy].name,
        args: Ty::list(&[]),
    })
}

/// `<C as FnOnce<A>>::Output` for a closure `C`: what it returns.
pub fn closure_output(items: &ItemTree, alias: AliasTy) -> Option<Ty> {
    if let Some(sig) = alias.args[0].fn_sig()
        && !sig.is_unsafe
        && !sig.is_variadic
        && sig.abi == flux_hir::Abi::Rust
        && !matches!(alias.args[0].kind(),TyKind::FnDef(def) if items.functions[def.function].target_features.is_some())
        && crate::fn_trait_kind(items, alias.trait_) == Some(crate::ClosureKind::FnOnce)
    {
        return Some(sig.ret());
    }
    let TyKind::Closure(_, args) = alias.args[0].kind() else {
        return None;
    };
    (crate::fn_trait_kind(items, alias.trait_) == Some(crate::ClosureKind::FnOnce))
        .then(|| ClosureArgs::split(args).ret())
}

/// The `impl Drop` block of `strukt`, if it has one.
pub fn drop_impl(items: &ItemTree, sigs: &Signatures, strukt: StructId) -> Option<ImplId> {
    let drop = *items.lang_traits.get(&sym::drop)?;
    let head = Some(crate::impl_index::Head::Adt(strukt));
    sigs.impl_index.impls_with_head(items, drop, head).find(|&imp| {
        matches!(sigs.impls.get(imp).map(|t| t.kind()), Some(TyKind::Adt(adt, _)) if adt.strukt == strukt)
    })
}

/// Whether dropping a `ty` runs code, given `env`, the elaborated bounds
/// in scope: it is, or has a part that is, a struct with a `Drop` impl,
/// or a type parameter that is not `Copy`, which may be one.
pub fn needs_drop(items: &ItemTree, sigs: &Signatures, env: &[Predicate], ty: Ty) -> bool {
    DropWalk {
        items,
        sigs,
        env,
        structs: 0,
        memo: rustc_hash::FxHashMap::default(),
        active: Vec::new(),
        cut: false,
    }
    .needs_drop(ty)
}

/// One [`needs_drop`]. A type is a DAG (`struct A(B, B)`), which a walk
/// that does not remember the structs it met sees as a tree; most walks
/// meet a few, for which a map costs more than it saves.
struct DropWalk<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    env: &'a [Predicate],
    /// How many structs the walk met: after [`DropWalk::UNREMEMBERED`],
    /// it remembers them in `memo`.
    structs: u32,
    memo: rustc_hash::FxHashMap<Ty, bool>,
    /// Active ADTs on the current recursion path so cyclic structs do not
    /// overflow the stack.
    active: Vec<Ty>,
    cut: bool,
}

impl DropWalk<'_> {
    const UNREMEMBERED: u32 = 16;

    fn needs_drop(&mut self, ty: Ty) -> bool {
        let (items, sigs, env) = (self.items, self.sigs, self.env);
        let ty = if ty.has_aliases() {
            normalize(items, sigs, &[], ty)
        } else {
            ty
        };
        match ty.kind() {
            TyKind::Tuple(elements) => elements.iter().any(|&e| self.needs_drop(e)),
            TyKind::Array(elem, len) => len.as_usize() != Some(0) && self.needs_drop(elem),
            TyKind::Slice(elem) => self.needs_drop(elem),
            // The erased concrete type may have a destructor.
            TyKind::Dynamic(_) => true,
            TyKind::Closure(_, args) => ClosureArgs::split(args)
                .upvar_types()
                .iter()
                .any(|&e| self.needs_drop(e)),
            // Holds a value it never drops.
            TyKind::Adt(adt, _) if crate::is_lang(items, adt.strukt, sym::manually_drop) => false,
            TyKind::Adt(adt, args) => {
                if self.active.contains(&ty) {
                    self.cut = true;
                    return false;
                }
                if self.active.len() >= GLOBAL_RECURSION_LIMIT {
                    self.cut = true;
                    return true;
                }
                self.structs += 1;
                let remember = self.structs > Self::UNREMEMBERED;
                if remember && let Some(&known) = self.memo.get(&ty) {
                    return known;
                }
                let outer_cut = std::mem::replace(&mut self.cut, false);
                self.active.push(ty);
                // Copy excludes destructors even when a stored associated
                // type has not been normalized to its concrete
                // representation yet. Unions never drop their fields automatically.
                let needs = !is_copy(items, sigs, env, ty)
                    && (drop_impl(items, sigs, adt.strukt).is_some()
                        || (!sigs.unions.contains(&adt.strukt)
                            && sigs.structs[adt.strukt].iter().any(|f| {
                                let field = f.subst(args);
                                self.needs_drop(field)
                            })));
                self.active.pop();
                if remember && !self.cut {
                    self.memo.insert(ty, needs);
                }
                self.cut |= outer_cut;
                needs
            }
            TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) => {
                !is_copy(items, sigs, env, ty)
            }
            _ => false,
        }
    }
}

/// Whether `function` is a destructor: `Drop::drop`, or an `impl Drop`
/// block's `drop`, which may not be called directly.
pub fn is_destructor(items: &ItemTree, function: FunctionId) -> bool {
    let data = &items.functions[function];
    let t = match data.owner {
        Some(Owner::Trait(t)) => Some(t),
        Some(Owner::Impl(imp)) => items.impls[imp].trait_,
        None => None,
    };
    t.and_then(|t| items.traits[t].lang)
        .is_some_and(|lang| lang == sym::drop)
}

/// The function a call of `instance` calls: for a trait's method with
/// known types, the method of the `impl` block for them, or the trait's
/// own default; any other function is itself.
pub fn resolve_instance(items: &ItemTree, sigs: &Signatures, instance: Instance) -> Instance {
    let instance = Instance {
        args: crate::ty::map_list(instance.args, |a| normalize(items, sigs, &[], a)),
        ..instance
    };
    let data = &items.functions[instance.function];
    let Some(Owner::Trait(t)) = data.owner else {
        return instance;
    };
    // An object's principal and supertrait methods dispatch through its
    // vtable, even when a blanket impl also matches the erased object type.
    if instance.args.first().is_some_and(|ty| {
        matches!(ty.kind(), TyKind::Dynamic(d)
        if crate::objects::supertraits_of(items, d.trait_).contains(&t))
    }) {
        return instance;
    }
    let count = 1 + items.traits[t].generics.len();
    let (header, own) = instance.args.split_at(count.min(instance.args.len()));
    let goal = Predicate {
        self_ty: header[0],
        trait_ref: TraitRef {
            trait_: t,
            name: items.traits[t].name,
            args: Ty::list(&header[1..]),
        },
    };
    if let Some((imp, mut args)) = select_impl(items, sigs, goal) {
        let found = items.impls[imp]
            .functions
            .iter()
            .copied()
            .find(|&f| items.functions[f].name == data.name);
        if let Some(function) = found {
            args.extend_from_slice(own);
            return Instance {
                function,
                args: Ty::list(&args),
            };
        }
        // The trait's default.
        return instance;
    }
    instance
}

/// Whether method `f` takes `Self` itself by value: `self`, not `&self`
/// or a pointer such as `self: Box<Self>`, which a trait object's vtable
/// can still dispatch on.
pub fn self_by_value(items: &ItemTree, f: FunctionId) -> bool {
    let function = &items.functions[f];
    function.has_self
        && matches!(
            function.params.first().map(|p| &p.ty),
            Some(flux_hir::TypeRef::Path(path)) if path.as_name() == Some(kw::SelfUpper)
        )
}

/// The constant a path to `c` names once its generic arguments are
/// known: for a trait's, the `impl` block's for them, or the trait's
/// default; any other constant is itself.
pub fn resolve_const(items: &ItemTree, sigs: &Signatures, c: ConstInstance) -> ConstInstance {
    let args = crate::ty::map_list(c.args, |a| normalize(items, sigs, &[], a));
    let c = ConstInstance { args, ..c };
    let data = &items.consts[c.konst];
    let (Some(Owner::Trait(t)), Some(name)) = (data.owner, data.name) else {
        return c;
    };
    let goal = Predicate {
        self_ty: args[0],
        trait_ref: TraitRef {
            trait_: t,
            name: items.traits[t].name,
            args: Ty::list(&args[1..]),
        },
    };
    if let Some((imp, impl_args)) = select_impl(items, sigs, goal) {
        let found = items.impls[imp]
            .consts
            .iter()
            .copied()
            .find(|&k| items.consts[k].name == Some(name));
        return match found {
            Some(konst) => ConstInstance {
                konst,
                args: Ty::list(&impl_args),
            },
            None => c,
        };
    }
    c
}

/// Whether a type contains interior mutability, independently of the active
/// variant or array length. References and raw pointers describe pointer slots,
/// not owned pointees. Static reads use this type-level property; promotion
/// validation separately inspects the actual value.
pub fn has_interior_mutability(items: &ItemTree, sigs: &Signatures, ty: Ty) -> bool {
    fn visit(
        items: &ItemTree,
        sigs: &Signatures,
        ty: Ty,
        seen: &mut rustc_hash::FxHashSet<Ty>,
    ) -> bool {
        let ty = normalize(items, sigs, &[], ty);
        if !seen.insert(ty) {
            return false;
        }
        match ty.kind() {
            TyKind::Adt(adt, _)
                if [sym::cell, sym::ref_cell, sym::unsafe_cell]
                    .iter()
                    .any(|&lang| crate::is_lang(items, adt.strukt, lang)) =>
            {
                true
            }
            TyKind::Opaque(opaque) => match sigs.hidden.get(&(opaque.function, opaque.index)) {
                Some(&hidden) => visit(items, sigs, hidden.subst(opaque.args), seen),
                None => true,
            },
            TyKind::Param(_) | TyKind::Alias(_) | TyKind::Dynamic(_) => true,
            TyKind::Array(elem, _) | TyKind::Slice(elem) => visit(items, sigs, elem, seen),
            TyKind::Tuple(_) | TyKind::Adt(..) | TyKind::Closure(..) => crate::contents(sigs, ty)
                .is_some_and(|fields| fields.iter().any(|&t| visit(items, sigs, t, seen))),
            _ => false,
        }
    }
    visit(items, sigs, ty, &mut rustc_hash::FxHashSet::default())
}

#[cfg(test)]
mod query_cache_tests {
    use super::*;

    #[test]
    fn completed_cycle_keeps_its_subproofs() {
        let mut memo = CoinductiveMemo::default();
        memo.enter();
        memo.enter();
        memo.enter();
        memo.remember("member", 0b101);
        memo.use_dependencies(0b010);
        memo.discharge();
        memo.leave();
        assert_eq!(memo.reusable(&"member", |first| first == 0), Some(0b011));
        assert_eq!(memo.reusable(&"member", |_| false), None);

        memo.discharge();
        memo.leave();
        assert_eq!(memo.reusable(&"member", |first| first == 0), Some(1));
        memo.discharge();
        memo.leave();
        assert_eq!(memo.reusable(&"member", |_| false), Some(0));

        memo.enter();
        memo.remember("failed cycle", 1);
        memo.leave();
        memo.enter();
        assert_eq!(memo.reusable(&"failed cycle", |_| true), None);
    }

    #[test]
    fn active_selection_bypasses_completed_root_answers() {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add(
            "active_queries.rs",
            "trait Value { type Out; } impl Value for bool { type Out = char; }",
        );
        let items = ItemTree::new(&mut db, root, Symbol::intern("active_queries"), false);
        let imp = items.impls.iter().next().unwrap().0;
        let trait_ = items.traits.iter().next().unwrap().0;
        let trait_ref = TraitRef {
            trait_,
            name: Symbol::intern("Value"),
            args: &[],
        };
        let goal = trait_ref.with_self(Ty::BOOL);
        let mut sigs = Signatures::default();
        sigs.impls.insert(imp, Ty::BOOL);
        sigs.impl_traits.insert(imp, trait_ref);
        sigs.impl_types.insert(
            imp,
            vec![(Symbol::intern("Out"), Ty::CHAR)].into_boxed_slice(),
        );
        sigs.impl_index = crate::impl_index::ImplIndex::new(&items, &sigs);
        let alias = Ty::alias(alias_of(&items, trait_ref, Ty::BOOL, Symbol::intern("Out")));
        let _scope = crate::remember_solver_queries(&items, &sigs);
        assert!(select_impl(&items, &sigs, goal).is_some());
        assert_eq!(normalize(&items, &sigs, &[], alias), Ty::CHAR);
        {
            let _reset = Selecting;
            SELECTION.with_borrow_mut(|s| s.active.push(goal));
            assert!(select_impl(&items, &sigs, goal).is_none());
            assert_eq!(normalize(&items, &sigs, &[], alias), alias);
        }
        assert!(select_impl(&items, &sigs, goal).is_some());
        assert_eq!(normalize(&items, &sigs, &[], alias), Ty::CHAR);
    }
}

#[cfg(test)]
mod rigid_solver_tests {
    use super::{RigidSolver, alias_of};
    use flux_hir::{ItemTree, SourceDb};
    use flux_intern::Symbol;
    use flux_ty_ir::{Projection, Signatures, TraitRef, Ty};

    #[test]
    fn candidates_need_output_bindings_and_independent_memberships() {
        let mut db = SourceDb::new();
        let file = db.add(
            "rigid.rs",
            "trait Source{type Out;}trait Goal{}impl<T:Source<Out=R>,R>Goal for T{}",
        );
        let items = ItemTree::new(&mut db, file, Symbol::intern("rigid"), false);
        let source = items
            .traits
            .iter()
            .find(|(_, t)| t.name == Symbol::intern("Source"))
            .unwrap()
            .0;
        let goal_trait = items
            .traits
            .iter()
            .find(|(_, t)| t.name == Symbol::intern("Goal"))
            .unwrap()
            .0;
        let imp = items.impls.iter().next().unwrap().0;
        let t = Ty::param(0, Symbol::intern("T"));
        let r = Ty::param(1, Symbol::intern("R"));
        let source_ref = TraitRef {
            trait_: source,
            name: Symbol::intern("Source"),
            args: &[],
        };
        let goal_ref = TraitRef {
            trait_: goal_trait,
            name: Symbol::intern("Goal"),
            args: &[],
        };
        let mut sigs = Signatures::default();
        sigs.impls.insert(imp, t);
        sigs.impl_traits.insert(imp, goal_ref);
        sigs.impl_predicates
            .insert(imp, Box::new([source_ref.with_self(t)]));
        sigs.impl_projections.insert(
            imp,
            Box::new([Projection {
                alias: alias_of(&items, source_ref, t, Symbol::intern("Out")),
                ty: r,
            }]),
        );
        sigs.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &sigs);
        let goal = goal_ref.with_self(Ty::BOOL);
        let solver = RigidSolver::new(&items, &sigs, &[], &[], &[]);
        assert_eq!(
            solver.candidate(goal),
            Some((imp, vec![Ty::BOOL, Ty::ERROR]))
        );
        assert!(solver.select_impl(goal).is_none());
        let memberships = [source_ref.with_self(Ty::BOOL)];
        let solver = RigidSolver::new(&items, &sigs, &memberships, &[], &[]);
        assert_eq!(
            solver.select_impl(goal),
            Some((
                imp,
                vec![
                    Ty::BOOL,
                    Ty::alias(alias_of(
                        &items,
                        source_ref,
                        Ty::BOOL,
                        Symbol::intern("Out")
                    ))
                ]
            ))
        );
        let mut nominal = sigs.clone();
        nominal.impls.insert(imp, Ty::tuple(&[t]));
        nominal.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &nominal);
        let solver = RigidSolver::new(&items, &nominal, &memberships, &[], &[]);
        assert_eq!(
            solver.candidate(goal_ref.with_self(Ty::tuple(&[Ty::BOOL]))),
            Some((
                imp,
                vec![
                    Ty::BOOL,
                    Ty::alias(alias_of(
                        &items,
                        source_ref,
                        Ty::BOOL,
                        Symbol::intern("Out")
                    ))
                ]
            ))
        );
        let equalities = [Projection {
            alias: alias_of(&items, source_ref, Ty::BOOL, Symbol::intern("Out")),
            ty: Ty::CHAR,
        }];
        let solver = RigidSolver::new(&items, &sigs, &[], &equalities, &[]);
        assert_eq!(
            solver.candidate(goal),
            Some((imp, vec![Ty::BOOL, Ty::CHAR]))
        );
        assert!(
            solver.select_impl(goal).is_none(),
            "an equality cannot manufacture trait membership"
        );
        let memberships = [source_ref.with_self(Ty::BOOL)];
        let solver = RigidSolver::new(&items, &sigs, &memberships, &equalities, &[]);
        assert_eq!(
            solver.select_impl(goal),
            Some((imp, vec![Ty::BOOL, Ty::CHAR]))
        );
    }
}

#[cfg(test)]
mod review_regression_tests {
    use super::*;
    use flux_hir::SourceDb;
    use flux_intern::Symbol;
    use flux_ty_ir::{ClosureId, ClosureKind, ClosureOwner, DynTy, IntTy, OpaqueTy};

    #[test]
    fn unbound_impl_param_and_unproven_projection_do_not_hold() {
        let mut db = SourceDb::new();
        let file = db.add(
            "sound.rs",
            r#"
            trait Source { type Out; }
            trait Goal {}
            trait Marker {}
            impl<T: Source<Out = (R, R)>, R> Goal for T {}
            impl<T: Source<Out = u8>> Marker for T {}
            "#,
        );
        let items = ItemTree::new(&mut db, file, Symbol::intern("sound"), false);
        let find_trait = |name: &str| {
            items
                .traits
                .iter()
                .find(|(_, t)| t.name.as_str() == name)
                .unwrap()
                .0
        };
        let source = find_trait("Source");
        let goal_tr = find_trait("Goal");
        let marker_tr = find_trait("Marker");
        let mut impls = items.impls.iter().map(|(id, _)| id);
        let goal_imp = impls.next().unwrap();
        let marker_imp = impls.next().unwrap();

        let t = Ty::param(0, Symbol::intern("T"));
        let r = Ty::param(1, Symbol::intern("R"));
        let source_ref = TraitRef {
            trait_: source,
            name: Symbol::intern("Source"),
            args: &[],
        };
        let goal_ref = TraitRef {
            trait_: goal_tr,
            name: Symbol::intern("Goal"),
            args: &[],
        };
        let marker_ref = TraitRef {
            trait_: marker_tr,
            name: Symbol::intern("Marker"),
            args: &[],
        };
        let mut sigs = Signatures::default();
        sigs.impls.insert(goal_imp, t);
        sigs.impl_traits.insert(goal_imp, goal_ref);
        sigs.impl_predicates
            .insert(goal_imp, Box::new([source_ref.with_self(t)]));
        sigs.impl_projections.insert(
            goal_imp,
            Box::new([Projection {
                alias: alias_of(&items, source_ref, t, Symbol::intern("Out")),
                ty: Ty::tuple(&[r, r]),
            }]),
        );
        sigs.impls.insert(marker_imp, t);
        sigs.impl_traits.insert(marker_imp, marker_ref);
        sigs.impl_predicates
            .insert(marker_imp, Box::new([source_ref.with_self(t)]));
        sigs.impl_projections.insert(
            marker_imp,
            Box::new([Projection {
                alias: alias_of(&items, source_ref, t, Symbol::intern("Out")),
                ty: Ty::int(IntTy::U8),
            }]),
        );
        sigs.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &sigs);

        // Unbound `R` must never satisfy `holds` or `select_impl`.
        assert!(!holds(
            &items,
            &sigs,
            &[source_ref.with_self(Ty::BOOL)],
            goal_ref.with_self(Ty::BOOL)
        ));
        assert!(select_impl(&items, &sigs, goal_ref.with_self(Ty::BOOL)).is_none());

        // `T: Source` without `T::Out = u8` must NOT satisfy `T: Marker`!
        let env = [source_ref.with_self(t)];
        assert!(!holds(&items, &sigs, &env, marker_ref.with_self(t)));
        assert!(select_definite_impl(&items, &sigs, marker_ref.with_self(t)).is_none());
    }

    #[test]
    fn unsized_params_and_copy_and_cache_isolation_work() {
        let mut db = SourceDb::new();
        let file = db.add(
            "unsized.rs",
            r#"
            trait FromSelf {}
            impl<T> FromSelf for T {}
            struct Ptr<T: ?Sized>(*const T);
            impl<T> Copy for Ptr<T> {}
            "#,
        );
        let items = ItemTree::new(&mut db, file, Symbol::intern("unsized"), true);
        let sized = items.lang_traits[&sym::sized];
        let copy = items.lang_traits[&sym::copy];
        let from_self = items
            .traits
            .iter()
            .skip(items.core.traits as usize)
            .find(|(_, t)| t.name.as_str() == "FromSelf")
            .unwrap()
            .0;
        let ptr_struct = items
            .structs
            .iter()
            .skip(items.core.structs as usize)
            .find(|(_, s)| s.name.as_str() == "Ptr")
            .unwrap()
            .0;
        let mut impls = items
            .impls
            .iter()
            .skip(items.core.impls as usize)
            .map(|(id, _)| id);
        let from_imp = impls.next().unwrap();
        let copy_imp = impls.next().unwrap();

        let t = Ty::param(0, Symbol::intern("T"));
        let ptr_t = Ty::adt(ptr_struct, Symbol::intern("Ptr"), &[t]);
        let from_ref = TraitRef {
            trait_: from_self,
            name: Symbol::intern("FromSelf"),
            args: &[],
        };
        let copy_ref = TraitRef {
            trait_: copy,
            name: Symbol::intern("Copy"),
            args: &[],
        };
        let mut sigs = Signatures {
            builtins: flux_ty_ir::Builtins::of(&items),
            ..Default::default()
        };
        sigs.impls.insert(from_imp, t);
        sigs.impl_traits.insert(from_imp, from_ref);
        sigs.impls.insert(copy_imp, ptr_t);
        sigs.impl_traits.insert(copy_imp, copy_ref);
        sigs.structs
            .insert(ptr_struct, Ty::list(&[Ty::raw_ptr(Mutability::Not, t)]));
        sigs.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &sigs);

        let _scope = crate::remember_solver_queries(&items, &sigs);
        // `evaluate_in` caches distinct `unsized_params` masks without conflating them.
        assert_eq!(
            evaluate_in(&items, &sigs, &[], &[false], from_ref.with_self(t)),
            Evaluation::Proven
        );
        assert_eq!(
            evaluate_in(&items, &sigs, &[], &[true], from_ref.with_self(t)),
            Evaluation::Unproven
        );
        assert_eq!(
            evaluate_in(&items, &sigs, &[], &[false], from_ref.with_self(t)),
            Evaluation::Proven
        );
        // Without a caller's `?Sized` table, `select_definite_impl` must not assume `T: Sized`.
        assert!(select_definite_impl(&items, &sigs, from_ref.with_self(t)).is_none());
        // `is_copy_in` respects `?Sized` params, and `is_copy` rejects `Dynamic` and `CStr`.
        assert!(is_copy_in(&items, &sigs, &[], &[false], ptr_t));
        assert!(!is_copy_in(&items, &sigs, &[], &[true], ptr_t));
        assert!(!is_copy(&items, &sigs, &[], Ty::new(TyKind::CStr)));
        let dyn_ty = Ty::new(TyKind::Dynamic(DynTy {
            callable: None,
            quantified: None,
            auto_traits: &[],
            trait_: from_self,
            name: Symbol::intern("FromSelf"),
            args: &[],
            assoc_traits: &[],
            assoc_names: &[],
            assoc_tys: &[],
        }));
        assert!(!is_copy(&items, &sigs, &[], dyn_ty));

        // Active selection bypasses `SolverQueriesScope::evaluated`.
        let sized_goal = TraitRef {
            trait_: sized,
            name: Symbol::intern("Sized"),
            args: &[],
        }
        .with_self(Ty::BOOL);
        assert_eq!(evaluate(&items, &sigs, &[], sized_goal), Evaluation::Proven);
        {
            let _reset = Selecting;
            SELECTION.with_borrow_mut(|s| s.active.push(from_ref.with_self(Ty::BOOL)));
            assert_eq!(
                evaluate_in(&items, &sigs, &[], &[true], from_ref.with_self(t)),
                Evaluation::Unproven
            );
        }
    }

    #[test]
    fn needs_drop_and_interior_mutability_and_coroutine_unwind_safe() {
        let mut db = SourceDb::new();
        let file = db.add(
            "drop_im.rs",
            r#"
            trait Tr { type Out; }
            impl Tr for bool { type Out = u8; }
            struct Projected(<bool as Tr>::Out);
            union RawUnion { a: core::cell::Cell<u8> }
            struct Loop(Loop);
            fn opaque_owner() {}
            "#,
        );
        let items = ItemTree::new(&mut db, file, Symbol::intern("drop_im"), true);
        let find_struct = |name: &str| {
            items
                .structs
                .iter()
                .skip(items.core.structs as usize)
                .find(|(_, s)| s.name.as_str() == name)
                .unwrap()
                .0
        };
        let cell_id = items.lang_enums[&sym::cell];
        let coro_id = items.lang_enums[&sym::coroutine];
        let proj_id = find_struct("Projected");
        let union_id = find_struct("RawUnion");
        let loop_id = find_struct("Loop");
        let tr_id = items
            .traits
            .iter()
            .skip(items.core.traits as usize)
            .find(|(_, t)| t.name.as_str() == "Tr")
            .unwrap()
            .0;
        let imp = items.impls.iter().nth(items.core.impls as usize).unwrap().0;
        let owner_fn = items
            .functions
            .iter()
            .skip(items.core.functions as usize)
            .find(|(_, f)| f.name.as_str() == "opaque_owner")
            .unwrap()
            .0;
        let tr_ref = TraitRef {
            trait_: tr_id,
            name: Symbol::intern("Tr"),
            args: &[],
        };
        let u8_ty = Ty::int(IntTy::U8);
        let cell_u8 = Ty::adt(cell_id, Symbol::intern("Cell"), &[u8_ty]);
        let alias = Ty::alias(alias_of(&items, tr_ref, Ty::BOOL, Symbol::intern("Out")));
        let proj_ty = Ty::adt(proj_id, Symbol::intern("Projected"), &[]);
        let union_ty = Ty::adt(union_id, Symbol::intern("RawUnion"), &[]);
        let loop_ty = Ty::adt(loop_id, Symbol::intern("Loop"), &[]);

        let mut sigs = Signatures {
            builtins: flux_ty_ir::Builtins::of(&items),
            ..Default::default()
        };
        sigs.impls.insert(imp, Ty::BOOL);
        sigs.impl_traits.insert(imp, tr_ref);
        sigs.impl_types
            .insert(imp, Box::new([(Symbol::intern("Out"), u8_ty)]));
        sigs.structs
            .insert(cell_id, Ty::list(&[Ty::param(0, Symbol::intern("T"))]));
        sigs.structs.insert(proj_id, Ty::list(&[alias]));
        sigs.structs.insert(union_id, Ty::list(&[cell_u8]));
        sigs.unions.insert(union_id);
        sigs.structs.insert(loop_id, Ty::list(&[loop_ty]));
        sigs.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &sigs);

        // `needs_drop`: normalizes projections, skips union fields, guards recursive structs.
        assert!(!needs_drop(&items, &sigs, &[], proj_ty));
        assert!(!needs_drop(&items, &sigs, &[], union_ty));
        assert!(!needs_drop(&items, &sigs, &[], loop_ty));

        // `has_interior_mutability`: slices, revealed/unrevealed opaques, params/aliases.
        assert!(has_interior_mutability(&items, &sigs, Ty::slice(cell_u8)));
        assert!(!has_interior_mutability(&items, &sigs, Ty::slice(u8_ty)));
        assert!(has_interior_mutability(
            &items,
            &sigs,
            Ty::param(0, Symbol::intern("T"))
        ));
        let opaque = Ty::opaque(OpaqueTy {
            function: owner_fn,
            index: 0,
            name: Symbol::intern("impl Tr"),
            args: &[],
            lifetimes: 0,
        });
        assert!(has_interior_mutability(&items, &sigs, opaque));
        sigs.hidden.insert((owner_fn, 0), u8_ty);
        assert!(!has_interior_mutability(&items, &sigs, opaque));
        sigs.hidden.insert((owner_fn, 0), cell_u8);
        assert!(has_interior_mutability(&items, &sigs, opaque));

        // Coroutine `UnwindSafe` checks `coroutine_witnesses`.
        let unwind_safe = items.lang_traits[&sym::unwind_safe];
        let unwind_ref = TraitRef {
            trait_: unwind_safe,
            name: Symbol::intern("UnwindSafe"),
            args: &[],
        };
        let cid = ClosureId {
            owner: ClosureOwner::Function(owner_fn),
            expr: flux_hir::ExprId::from_raw(0),
        };
        let closure = Ty::closure(
            cid,
            &[
                ClosureKind::FnOnce.as_ty(),
                Ty::tuple(&[Ty::UNIT, Ty::UNIT]),
                Ty::UNIT,
            ],
        );
        let coro = Ty::adt(coro_id, Symbol::intern("Coroutine"), &[closure, Ty::UNIT]);
        assert!(requires_coroutine_witness(
            &items,
            &sigs,
            unwind_ref.with_self(coro)
        ));
        sigs.coroutine_witnesses.insert(
            cid,
            Ty::list(&[Ty::new(TyKind::Ref(Mutability::Mut, u8_ty))]),
        );
        assert!(!holds(&items, &sigs, &[], unwind_ref.with_self(coro)));
        sigs.coroutine_witnesses.insert(cid, Ty::list(&[u8_ty]));
        assert!(holds(&items, &sigs, &[], unwind_ref.with_self(coro)));
    }

    #[test]
    fn normalizer_cycle_cut_does_not_poison_done_and_dyn_projections_disambiguate() {
        let mut db = SourceDb::new();
        let file = db.add(
            "norm_dyn.rs",
            r#"
            trait Tr { type Out; }
            trait Sup1 { type Item; }
            trait Sup2 { type Item; }
            trait Comb: Sup1 + Sup2 {}
            "#,
        );
        let items = ItemTree::new(&mut db, file, Symbol::intern("norm_dyn"), false);
        let find_trait = |name: &str| {
            items
                .traits
                .iter()
                .find(|(_, t)| t.name.as_str() == name)
                .unwrap()
                .0
        };
        let tr = find_trait("Tr");
        let sup1 = find_trait("Sup1");
        let sup2 = find_trait("Sup2");
        let comb = find_trait("Comb");
        let mut sigs = Signatures::default();
        sigs.traits.insert(
            comb,
            flux_ty_ir::TraitSig {
                supertraits: Box::new([
                    TraitRef {
                        trait_: sup1,
                        name: Symbol::intern("Sup1"),
                        args: &[],
                    },
                    TraitRef {
                        trait_: sup2,
                        name: Symbol::intern("Sup2"),
                        args: &[],
                    },
                ]),
                ..Default::default()
            },
        );
        let tr_ref = TraitRef {
            trait_: tr,
            name: Symbol::intern("Tr"),
            args: &[],
        };
        let a_alias = alias_of(&items, tr_ref, Ty::BOOL, Symbol::intern("Out"));
        let b_alias = alias_of(&items, tr_ref, Ty::CHAR, Symbol::intern("Out"));
        let a = Ty::alias(a_alias);
        let b = Ty::alias(b_alias);
        // `A -> (B, bool)`, `B -> A`. Normalizing `(A, B)`:
        // When normalizing `A`, `B` hits a cycle cut at `A` and returns `A`.
        // `done` must NOT cache `B -> A`; normalizing the sibling `B` must yield `(B, bool)`.
        let env = [
            Projection {
                alias: a_alias,
                ty: Ty::tuple(&[b, Ty::BOOL]),
            },
            Projection {
                alias: b_alias,
                ty: a,
            },
        ];
        assert_eq!(
            normalize(&items, &sigs, &env, Ty::tuple(&[a, b])),
            Ty::tuple(&[Ty::tuple(&[a, Ty::BOOL]), Ty::tuple(&[b, Ty::BOOL])])
        );

        // `dyn_projections` distinguishes same-named associated types across supertraits.
        let item = Symbol::intern("Item");
        let d = DynTy {
            callable: None,
            quantified: None,
            auto_traits: &[],
            trait_: comb,
            name: Symbol::intern("Comb"),
            args: &[],
            assoc_traits: flux_ty_ir::trait_id_list(&[sup1, sup2]),
            assoc_names: flux_ty_ir::symbol_list(&[item, item]),
            assoc_tys: Ty::list(&[Ty::BOOL, Ty::CHAR]),
        };
        let dyn_ty = Ty::new(TyKind::Dynamic(d));
        let projs = dyn_projections(&items, &sigs, dyn_ty, d);
        assert_eq!(projs.len(), 2);
        assert!(
            projs
                .iter()
                .any(|p| p.alias.trait_ == sup1 && p.ty == Ty::BOOL)
        );
        assert!(
            projs
                .iter()
                .any(|p| p.alias.trait_ == sup2 && p.ty == Ty::CHAR)
        );
    }
}
