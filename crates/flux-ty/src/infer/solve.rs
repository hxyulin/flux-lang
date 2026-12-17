//! Traits in a body: the obligations calls create, selecting the `impl`
//! block or bound that meets each, and the methods and associated
//! functions found through traits.
//!
//! An obligation `ty: Tr` is met by a bound in scope (for generic
//! parameters) or by the one `impl` block of `Tr` whose header unifies
//! with it, whose own bounds become obligations in turn. While `ty` is an
//! unknown variable, or more than one block may apply, it waits; at the
//! end, integer variables take their default and what is left is
//! reported.

use rustc_hash::{FxHashMap, FxHashSet};

use flux_hir::{AssocItem, ExprId, FunctionId, ImplId, Owner, TraitId};
use flux_intern::Symbol;
use flux_solve::traits::{owner_param_count, predicates_of};
use flux_syntax::TextRange;

use super::Ctx;
use crate::Mutability;
use crate::traits::{Predicate, TraitRef};
use crate::ty::{AliasTy, InferVar, IntTy, Ty, TyKind};

type ProbeGoal = (Ty, TraitId, Option<&'static [Ty]>, u32);

#[derive(Debug, Clone, Copy)]
pub(super) struct Obligation {
    pub pred: Predicate,
    /// The obligation it came from through `impl` blocks' bounds, which
    /// rustc names when it is not met.
    pub root: Predicate,
    pub range: TextRange,
    pub kind: ObligationKind,
    /// How many `impl` blocks' bounds it is from `root`.
    pub depth: u32,
    /// Consecutive auto-trait ancestors; an inductive edge clears the path.
    pub auto_parent: Option<u32>,
    /// Unnormalized selected output for trait membership in a constant initializer.
    pub const_output: Option<Ty>,
    /// When it, or the obligation it came from, was registered: the order
    /// obligations are selected in.
    order: u32,
}

/// Ambiguous obligations that only a change of one of their inference
/// variables can settle, so that passes over the others skip them.
#[derive(Default)]
pub(super) struct Stalled {
    /// `None` once woken.
    obligations: Vec<Option<Obligation>>,
    waiting: FxHashMap<InferVar, Waiting>,
    woken: Vec<u32>,
    /// How many obligations the body has registered.
    registered: u32,
}

/// The obligations waiting for one variable.
#[derive(Default)]
struct Waiting {
    /// For it alone.
    alone: Vec<u32>,
    /// For it or another.
    others: Vec<u32>,
}

impl Stalled {
    /// Unknown variable `var` changed.
    pub(super) fn wake(&mut self, var: InferVar) {
        if !self.waiting.is_empty()
            && let Some(waiting) = self.waiting.remove(&var)
        {
            self.woken.extend(waiting.alone);
            self.woken.extend(waiting.others);
        }
    }

    /// Unknown variable `var` became another name of `root`, which is
    /// unknown in the same way: that settles only an obligation with
    /// several variables, two of which may now be equal.
    pub(super) fn rename(&mut self, var: InferVar, root: InferVar) {
        if !self.waiting.is_empty()
            && let Some(mut waiting) = self.waiting.remove(&var)
        {
            self.woken.append(&mut waiting.others);
            let into = &mut self.waiting.entry(root).or_default().alone;
            if into.len() < waiting.alone.len() {
                std::mem::swap(into, &mut waiting.alone);
            }
            into.append(&mut waiting.alone);
        }
    }

    fn park(&mut self, ob: Obligation, vars: Vec<InferVar>) {
        let index = self.obligations.len() as u32;
        self.obligations.push(Some(ob));
        if let [var] = vars[..] {
            self.waiting.entry(var).or_default().alone.push(index);
            return;
        }
        for var in vars {
            self.waiting.entry(var).or_default().others.push(index);
        }
    }

    /// Moves what was woken to its place among `obligations`.
    fn take_woken(&mut self, obligations: &mut Vec<Obligation>) {
        if self.woken.is_empty() {
            return;
        }
        // One may wait on several variables that changed.
        self.woken.sort_unstable();
        for index in self.woken.drain(..) {
            obligations.extend(self.obligations[index as usize].take());
        }
        obligations.sort_by_key(|ob| ob.order);
    }

    fn take_all(&mut self, obligations: &mut Vec<Obligation>) {
        self.waiting.clear();
        self.woken.clear();
        if !self.obligations.is_empty() {
            obligations.extend(self.obligations.drain(..).flatten());
            obligations.sort_by_key(|ob| ob.order);
        }
    }
}

/// How an unmet obligation is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ObligationKind {
    /// "the trait bound `S: Tr` is not satisfied"
    Bound,
    /// A bound of the block an item was found in, on a type known when it
    /// was: "the method `m` exists for struct `W<S>`, but its trait
    /// bounds were not satisfied". `what` is "method" or "associated
    /// function or constant".
    ItemBounds {
        what: &'static str,
        name: Symbol,
        ty: Ty,
    },
    /// `Self: Tr` for `Tr::f()` or `Tr::N`, whose `Self` must become
    /// known; `range` is the call's or path's, where rustc reports it if
    /// it does not.
    TraitCall { range: TextRange, constant: bool },
    /// An operator's trait, for operands of these types: "cannot add `S`
    /// to `S`".
    Operator { op: Op, lhs: Ty, rhs: Ty },
    /// `F: From<E>` for `?` on a `Result<T, E>` in a function returning
    /// `Result<U, F>`: "`?` couldn't convert the error to `F`".
    QuestionMark { target: Ty },
}

/// An operator, for messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Op {
    Binary(flux_hir::BinaryOp),
    Unary(flux_hir::UnaryOp),
}

/// An associated type whose `Self` was not known when it was met: `var`
/// stands for it until it is. If `expected` is set (from a bound's
/// `Tr<Out = u8>`), a mismatch is rustc's E0271 at `range`.
#[derive(Debug, Clone, Copy)]
pub(super) struct PendingProjection {
    pub alias: AliasTy,
    pub var: Ty,
    pub range: TextRange,
    pub expected: bool,
}

pub(super) enum Selection {
    /// Met, if these are.
    Met(Vec<Predicate>),
    Ambiguous,
    Unmet,
}

/// Where a call is, for the spans of its obligations.
#[derive(Debug, Clone, Copy)]
pub(super) struct CallSite<'s> {
    /// The callee path, or the method's name.
    pub callee: TextRange,
    pub whole: TextRange,
    /// The receiver of a method call, the first argument.
    pub receiver: Option<ExprId>,
    pub args: &'s [ExprId],
    /// `<S as Tr>`'s `S`, where a failed `Self: Tr` is reported.
    pub qself: Option<TextRange>,
    /// The expression whose generic arguments were written.
    pub expr: ExprId,
}

impl<'a> Ctx<'a> {
    /// The `impl` blocks of `t` whose header may unify with `self_ty`,
    /// resolved at the top: every block for a variable, which unifies
    /// with any type; otherwise those [`ImplIndex::matching`] gives, as
    /// a parameter or associated type unifies only with itself.
    ///
    /// [`ImplIndex::matching`]: crate::impl_index::ImplIndex::matching
    fn candidate_impls(&self, t: TraitId, self_ty: Ty) -> crate::impl_index::ImplsFor<'a> {
        let (items, index) = (self.items, &self.sigs.impl_index);
        match self_ty.kind() {
            TyKind::Infer(_) => index.impls_for(items, t, self_ty),
            _ => index.matching(items, t, self_ty),
        }
    }

    /// The signature of `function` called with generic arguments `args`,
    /// its associated types normalized.
    /// Whether the signature [`Self::instance_sig`] gives has associated
    /// types, which inference may tell more about.
    pub(super) fn signature_projects(&self, function: FunctionId, args: &[Ty]) -> bool {
        let sig = &self.sigs[function];
        sig.ret.has_aliases()
            || sig.params.iter().chain(args).any(|ty| ty.has_aliases())
            || (Some(function) == self.owner_fn && !self.own_opaques.is_empty())
    }

    pub(super) fn instance_sig(
        &mut self,
        function: FunctionId,
        args: &[Ty],
    ) -> std::borrow::Cow<'a, crate::FnSig> {
        let sigs = self.sigs;
        let sig = &sigs[function];
        let has_aliases = sig.ret.has_aliases()
            || sig.params.iter().any(|p| p.has_aliases())
            || (Some(function) == self.owner_fn && !self.own_opaques.is_empty());
        if args.is_empty() && !has_aliases {
            return std::borrow::Cow::Borrowed(sig);
        }
        let sig = sig.subst(args);
        // Substitution can introduce projections through a caller or opaque
        // bound even when the declaration contains only plain parameters.
        let has_aliases =
            has_aliases || sig.ret.has_aliases() || sig.params.iter().any(|ty| ty.has_aliases());
        if !has_aliases {
            return std::borrow::Cow::Owned(sig);
        }
        let origin = TextRange::default();
        std::borrow::Cow::Owned(crate::FnSig {
            params: sig
                .params
                .iter()
                .map(|&p| self.normalize(p, origin))
                .collect(),
            ret: self.normalize(sig.ret, origin),
        })
    }
}

impl Ctx<'_> {
    /// The bounds of each struct `ty` names, which a type at `range` must
    /// meet; `written` if it is written there. As in rustc, a struct type
    /// a written type already needed is not checked again, nor in a
    /// constant's value one its type names.
    pub(super) fn register_wf(&mut self, ty: Ty, range: TextRange, written: bool) {
        match ty.kind() {
            TyKind::Adt(adt, args) => {
                for &arg in args {
                    self.register_wf(arg, range, written);
                }
                let known = self.known(ty);
                if written && !self.written_wf.insert(known)
                    || !written && self.signature_wf.contains(&known)
                {
                    return;
                }
                let preds = self.sigs.struct_predicates.get(adt.strukt);
                for p in preds.into_iter().flatten() {
                    self.register(p.subst(args), range, ObligationKind::Bound);
                }
                let projections = self.sigs.struct_projections.get(adt.strukt);
                for p in projections.into_iter().flatten() {
                    self.register_projection(p.subst(args), range);
                }
            }
            TyKind::Tuple(elements) => {
                for &e in elements {
                    self.register_wf(e, range, written);
                }
            }
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.register_wf(t, range, written)
            }
            TyKind::FnPtr(sig) => {
                for &t in sig.inputs_output {
                    self.register_wf(t, range, written);
                }
            }
            _ => {}
        }
    }

    /// Notes the struct types `ty`, a constant's type, names: what is
    /// reported with the constant is not reported again in its value.
    pub(super) fn signature_wf(&mut self, ty: Ty) {
        match ty.kind() {
            TyKind::Adt(_, args) => {
                for &arg in args {
                    self.signature_wf(arg);
                }
                self.written_wf.insert(ty);
                self.signature_wf.insert(ty);
            }
            TyKind::Tuple(elements) => elements.iter().for_each(|&e| self.signature_wf(e)),
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.signature_wf(t)
            }
            TyKind::FnPtr(sig) => sig.inputs_output.iter().for_each(|&t| self.signature_wf(t)),
            _ => {}
        }
    }

    /// The bounds of struct `ty`, built by a constructor or struct
    /// expression whose field values are `values` (by field index): each
    /// where rustc reports it, at the one value whose field's type has
    /// the bound's parameter, else at `fallback`.
    pub(super) fn register_struct_bounds(
        &mut self,
        ty: Ty,
        values: &[Option<ExprId>],
        fallback: TextRange,
    ) {
        let TyKind::Adt(adt, args) = ty.kind() else {
            return;
        };
        let sigs = self.sigs;
        let fields = sigs.structs[adt.strukt];
        let range = |this: &Self, self_ty: Ty| {
            let Some(param) = first_param(self_ty) else {
                return fallback;
            };
            let mut found = fields
                .iter()
                .enumerate()
                .filter(|(_, f)| mentions(**f, param));
            match (found.next(), found.next()) {
                (Some((i, _)), None) => match values.get(i) {
                    Some(Some(value)) => this.range(*value),
                    _ => fallback,
                },
                _ => fallback,
            }
        };
        for p in sigs.struct_predicates.get(adt.strukt).into_iter().flatten() {
            let at = range(self, p.self_ty);
            self.register(p.subst(args), at, ObligationKind::Bound);
        }
        for p in sigs
            .struct_projections
            .get(adt.strukt)
            .into_iter()
            .flatten()
        {
            let at = range(self, p.alias.args[0]);
            self.register_projection(p.subst(args), at);
        }
    }

    /// What a bound says an associated type is (`S: Shape<Out = i32>`),
    /// at `range` if it is not.
    pub(super) fn register_projection(&mut self, p: crate::traits::Projection, range: TextRange) {
        let expected = self.normalize(p.ty, range);
        let var = self.new_var(false, range);
        self.unify(var, expected);
        self.projections.push(PendingProjection {
            alias: p.alias,
            var,
            range,
            expected: true,
        });
    }

    /// `pred` with its associated types normalized: `<S as Tr>::Out:
    /// Marker` is about what `Out` is.
    pub(super) fn normalize_predicate(&mut self, pred: Predicate, range: TextRange) -> Predicate {
        if !pred.self_ty.has_aliases() && !pred.trait_ref.args.iter().any(|a| a.has_aliases()) {
            return pred;
        }
        let args = crate::ty::map_list(pred.trait_ref.args, |a| self.normalize(a, range));
        Predicate {
            self_ty: self.normalize(pred.self_ty, range),
            trait_ref: TraitRef {
                args,
                ..pred.trait_ref
            },
        }
    }

    pub(super) fn register(&mut self, pred: Predicate, range: TextRange, kind: ObligationKind) {
        let pred = self.normalize_predicate(pred, range);
        let order = self.stalled.registered;
        self.stalled.registered += 1;
        self.obligations.push(Obligation {
            order,
            pred,
            root: pred,
            range,
            kind,
            depth: 0,
            auto_parent: None,
            const_output: None,
        });
    }

    /// Whether `f` holds, leaving the variables as they were.
    pub(super) fn probe(&mut self, f: impl FnOnce(&mut Self) -> bool) -> bool {
        // An undo log rather than a copy of every variable: most probes
        // change a few, in bodies with thousands.
        let (vars, undo) = (self.vars.len(), self.undo.len());
        let floor = self.undo_floor.replace(vars);
        let projections = self.projections.len();
        let deferred_auto_traits = self.deferred_auto_traits.len();
        let diagnostics = self.diagnostics.len();
        let obligations = self.obligations.len();
        let kind_requirements = self.kind_requirements.len();
        let result = f(self);
        for (var, value) in self.undo.drain(undo..).rev() {
            self.vars[var as usize].0 = value;
        }
        self.vars.truncate(vars);
        self.undo_floor = floor;
        self.projections.truncate(projections);
        self.deferred_auto_traits.truncate(deferred_auto_traits);
        self.diagnostics.truncate(diagnostics);
        self.obligations.truncate(obligations);
        self.kind_requirements.truncate(kind_requirements);
        result
    }

    /// Selects what can be, until nothing changes, reporting obligations
    /// that cannot be met.
    pub(super) fn select_obligations(&mut self) {
        debug_assert!(self.undo_floor.is_none(), "selection inside a probe");
        // Share expansions only within this pass and diagnostic provenance.
        // The first expansion keeps its nested obligations and registered
        // impl projections in this context; sharing never crosses rollback.
        // Keep the depth: recursive requirements must still reach the existing
        // overflow diagnostic, and successes near the limit are not proofs.
        let mut expanded = FxHashSet::default();
        let mut pending = std::mem::take(&mut self.obligation_scratch);
        loop {
            let mut progress = self.select_projections();
            self.stalled.take_woken(&mut self.obligations);
            std::mem::swap(&mut pending, &mut self.obligations);
            for mut ob in pending.drain(..) {
                // Flags reject nested inference variables without traversing
                // their potentially shared type DAG to resolve them first.
                let self_ty =
                    self.coroutine_auto_trait_type(ob.pred.self_ty, ob.pred.trait_ref.trait_);
                let self_ty = if self_ty != ob.pred.self_ty && self_ty.has_aliases() {
                    // A newly inferred receiver can reveal projections that
                    // were absent when the obligation was registered.
                    let normalized = self.normalize(self_ty, ob.range);
                    ob.pred.self_ty = normalized;
                    normalized
                } else {
                    self_ty
                };
                let pred = Predicate {
                    self_ty,
                    trait_ref: TraitRef {
                        args: crate::ty::map_list(ob.pred.trait_ref.args, |a| self.shallow(a)),
                        ..ob.pred.trait_ref
                    },
                };
                let auto_trait =
                    flux_solve::traits::is_auto_trait(self.items, pred.trait_ref.trait_);
                if auto_trait
                    && !pred.self_ty.has_infer()
                    && !pred.trait_ref.args.iter().any(|t| t.has_infer())
                {
                    let mut parent = ob.auto_parent;
                    let mut repeated = false;
                    while let Some(index) = parent {
                        let (ancestor, previous) = self.auto_trait_paths[index as usize];
                        if ancestor == pred {
                            repeated = true;
                            break;
                        }
                        parent = previous;
                    }
                    if repeated {
                        progress = true;
                        continue;
                    }
                }
                let key = (pred, ob.root, ob.range, ob.kind, ob.depth, ob.const_output);
                let stable = rigid_goal_type(pred.self_ty)
                    && pred.trait_ref.args.iter().all(|&a| rigid_goal_type(a))
                    && ob.const_output.is_none_or(rigid_goal_type)
                    && self.stable_solver_env();
                // For a closed auto-trait goal, any child cut off by the
                // recursion check already has an expansion on the first
                // path. Other paths do not need their own copy of the goal.
                if stable && expanded.contains(&key) {
                    continue;
                }
                if flux_solve::traits::requires_coroutine_witness(self.items, self.sigs, pred) {
                    // This is an actual obligation, not a speculative candidate.
                    // MIR must publish a witness and prove it before export.
                    self.deferred_auto_traits.push(Obligation { pred, ..ob });
                    progress = true;
                    continue;
                }
                // `thread::scope` asks whether everything a closure captures is
                // `Send`, for each closure. Expanding such a goal into
                // obligations visits a type once for each path that reaches it.
                // A proof needs no type to be inferred, and reaches a leaf that
                // only a long path leads to.
                if auto_trait && stable && ob.const_output.is_none() && self.proves_auto_trait(pred)
                {
                    progress = true;
                    continue;
                }
                match self.select_predicate(
                    Predicate {
                        self_ty: pred.self_ty,
                        ..ob.pred
                    },
                    ob.const_output,
                ) {
                    Selection::Met(nested) => {
                        if stable {
                            expanded.insert(key);
                        }
                        progress = true;
                        // A method's trait that holds through an `impl`
                        // block whose own bounds do not (`i32: Into<u8>`
                        // for `.into()` once its type is known) is the
                        // unmet bound of the block, as rustc reports it.
                        let item_bounds = matches!(ob.kind, ObligationKind::ItemBounds { .. });
                        let kind = match ob.kind {
                            ObligationKind::TraitCall { .. }
                            | ObligationKind::ItemBounds { .. } => ObligationKind::Bound,
                            kind => kind,
                        };
                        // A bound that needs itself, or ever larger types,
                        // overflows, as in rustc.
                        if ob.depth > 128 && !nested.is_empty() {
                            let root = self.describe_predicate(ob.root);
                            self.error(
                                ob.range,
                                format!("overflow evaluating the requirement `{root}`"),
                            );
                            continue;
                        }
                        let auto_parent = if auto_trait && !nested.is_empty() {
                            let index = self.auto_trait_paths.len() as u32;
                            self.auto_trait_paths.push((pred, ob.auto_parent));
                            Some(index)
                        } else {
                            None
                        };
                        for pred in nested {
                            let pred = self.normalize_predicate(pred, ob.range);
                            let auto_parent = auto_parent.filter(|_| {
                                flux_solve::traits::is_auto_trait(self.items, pred.trait_ref.trait_)
                            });
                            self.obligations.push(Obligation {
                                pred,
                                root: if item_bounds { pred } else { ob.root },
                                kind,
                                depth: ob.depth + 1,
                                auto_parent,
                                const_output: None,
                                ..ob
                            });
                        }
                    }
                    Selection::Ambiguous => match self.stalled_on(&ob) {
                        Some(vars) => self.stalled.park(ob, vars),
                        None => self.obligations.push(ob),
                    },
                    Selection::Unmet => {
                        progress = true;
                        self.report_unmet(ob);
                    }
                }
            }
            if !progress {
                break;
            }
        }
        if pending.capacity() > self.obligation_scratch.capacity() {
            self.obligation_scratch = pending;
        }
    }

    /// Whether the closed auto-trait goal `pred` holds without the caller's
    /// bounds. The body's goals share one solver, which keeps what it proved.
    fn proves_auto_trait(&self, pred: Predicate) -> bool {
        self.auto_trait_proofs
            .get_or_init(|| {
                flux_solve::traits::RigidSolver::new(self.items, self.sigs, &[], &[], &[])
            })
            .evaluate(pred)
            == flux_solve::traits::Evaluation::Proven
    }

    /// The variables of which one must change before ambiguous `ob` can be
    /// selected; `None` if something else may settle it too, such as what
    /// a closure in it captures.
    fn stalled_on(&mut self, ob: &Obligation) -> Option<Vec<InferVar>> {
        if ob.const_output.is_some() || !self.stable_solver_env() {
            return None;
        }
        // Nothing is selected for an unknown type, whatever the arguments.
        if let TyKind::Infer(var) = self.shallow(ob.pred.self_ty).kind()
            && !self.unknown(var).0
            && !self.float_var(var)
        {
            return Some(vec![var]);
        }
        let mut vars = Vec::new();
        let mut pending = vec![ob.pred.self_ty];
        pending.extend(ob.pred.trait_ref.args);
        // Types share parts: give up on large ones rather than revisit those.
        let mut budget = 64;
        while let Some(ty) = pending.pop() {
            if budget == 0 {
                return None;
            }
            budget -= 1;
            let ty = self.shallow(ty);
            match ty.kind() {
                TyKind::Infer(var) => vars.push(var),
                TyKind::Closure(..)
                | TyKind::Alias(_)
                | TyKind::Opaque(_)
                | TyKind::FnDef(_)
                | TyKind::FnPtr(_) => return None,
                _ => pending.extend(ty.children()),
            }
        }
        vars.sort_unstable_by_key(|var| var.0);
        vars.dedup();
        (!vars.is_empty()).then_some(vars)
    }

    /// Whether a bound or an associated type still waits for inference.
    pub(super) fn has_pending_obligations(&self) -> bool {
        !self.obligations.is_empty()
            || !self.projections.is_empty()
            || self.stalled.obligations.iter().any(Option::is_some)
    }

    /// Replaces the variables of pending associated types whose `Self` is
    /// now known; whether any was.
    pub(super) fn select_projections(&mut self) -> bool {
        let mut pending = std::mem::take(&mut self.projection_scratch);
        std::mem::swap(&mut pending, &mut self.projections);
        let mut progress = false;
        for p in pending.drain(..) {
            // An input projection may now be known (for example an
            // iterator's Item passed to FnOnce). Normalize nested inputs
            // before matching the associated output against caller bounds.
            let alias = p.alias.map_args(|a| {
                let a = self.normalize(a, p.range);
                self.known(a)
            });
            // Known, without an `impl` block or a bound that says what
            // it is: an associated type of a generic parameter, rigid.
            let found = self
                .try_normalize(alias, p.range)
                .or_else(|| {
                    self.keeps_family_projection(alias)
                        .then_some(Ty::alias(alias))
                })
                .or_else(|| {
                    // A diverging input still needs its later constraints.
                    // Its fallback has not selected an associated type yet.
                    (!Ty::alias(alias).has_infer())
                        .then(|| self.normalize(Ty::alias(alias), p.range))
                });
            match found {
                Some(ty) => {
                    progress = true;
                    let ty = self.normalize(ty, p.range);
                    // A previous selection may have bound this variable to a
                    // projection before its inputs became concrete. Compare
                    // both outputs in the same current normalization context.
                    let expected = self.known(p.var);
                    let expected = self.normalize(expected, p.range);
                    if !self.unify(expected, ty) {
                        let iterator_item = self.items.traits[alias.trait_]
                            .lang
                            .is_some_and(|l| l.as_str() == "iterator")
                            && alias.name.as_str() == "Item";
                        let message = if iterator_item {
                            format!(
                                "expected `{}` to be an iterator that yields `{}`, but it yields `{}`",
                                self.describe(alias.args[0]),
                                self.describe(p.var),
                                self.describe(ty)
                            )
                        } else {
                            format!(
                                "type mismatch resolving `{} == {}`",
                                self.describe(Ty::alias(alias)),
                                self.describe(p.var)
                            )
                        };
                        if p.expected {
                            self.error(p.range, message);
                        } else {
                            self.mismatch(p.var, ty, p.range);
                        }
                    }
                }
                None => self.projections.push(PendingProjection { alias, ..p }),
            }
        }
        if pending.capacity() > self.projection_scratch.capacity() {
            self.projection_scratch = pending;
        }
        progress
    }

    /// An abstract family with known owner inputs keeps its projection key.
    /// Relating occurrences of that family can infer its remaining arguments.
    fn keeps_family_projection(&mut self, alias: AliasTy) -> bool {
        !alias.family_args.is_empty()
            && alias.args.iter().all(|arg| !arg.has_infer())
            && (matches!(
                alias.args[0].kind(),
                TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_)
            ) || flux_solve::traits::in_env(
                self.sigs,
                &self.param_env,
                flux_solve::traits::alias_predicate(alias),
            ))
    }

    /// Normalizes a signature type at body entry without re-registering impl
    /// predicates already checked by `traits::check_well_formed`.
    pub(super) fn normalize_signature(&mut self, ty: Ty, origin: TextRange) -> Ty {
        let prev = self.register_normalize_predicates;
        self.register_normalize_predicates = false;
        let out = self.normalize(ty, origin);
        self.register_normalize_predicates = prev;
        out
    }

    /// `ty` with each associated type in it replaced by what it is, where
    /// that is known: from the bounds in scope or the `impl` block for its
    /// types. One whose `Self` is not known yet becomes a variable;
    /// one of a generic parameter without a binding stays.
    pub(super) fn normalize(&mut self, ty: Ty, origin: TextRange) -> Ty {
        let ty = self.reveal_own(ty);
        if !ty.has_aliases() {
            return ty;
        }
        match ty.kind() {
            TyKind::Alias(alias) => {
                if self.normalizing.len() >= 128 {
                    self.error(origin, "overflow evaluating associated type requirements");
                    return Ty::ERROR;
                }
                // Known variables replaced, so that an alias met again
                // through an `impl` block's fresh variables is the same.
                let alias = alias.map_args(|a| {
                    let a = self.normalize(a, origin);
                    self.known(a)
                });
                let args = alias.args;
                if self.normalizing.contains(&alias) {
                    let message = format!(
                        "overflow evaluating the requirement `{} == _`",
                        Ty::alias(alias)
                    );
                    if !self.diagnostics.iter().any(|d| d.message == message) {
                        self.error(origin, message);
                    }
                    return Ty::ERROR;
                }
                if let Some(ty) = self.try_normalize(alias, origin) {
                    self.normalizing.push(alias);
                    let normalized = self.normalize(ty, origin);
                    self.normalizing.pop();
                    return normalized;
                }
                // The trait's arguments may pick the block too
                // (`<u8 as TryFrom<?T>>::Error`).
                let unknown = args
                    .iter()
                    .chain(alias.family_args)
                    .any(|arg| arg.has_infer());
                // A known type that does not implement the trait
                // (reported where it is written).
                if !unknown
                    && args
                        .iter()
                        .chain(alias.family_args)
                        .all(|ty| !ty.has_params() && !ty.has_aliases() && !ty.has_opaques())
                {
                    return Ty::ERROR;
                }
                if unknown {
                    // A rigid owner keeps its family projection key during
                    // inference. Relating M::Output<?T> to M::Output<Vec<U>>
                    // can then infer T before a closure body needs its type.
                    // An unknown owner still needs a delayed projection: its
                    // eventual impl may erase or transform the family input.
                    if self.keeps_family_projection(alias) {
                        return Ty::alias(alias);
                    }
                    let var = self.new_var(false, origin);
                    self.projections.push(PendingProjection {
                        alias,
                        var,
                        range: origin,
                        expected: false,
                    });
                    return var;
                }
                Ty::alias(alias)
            }
            TyKind::Tuple(list) => {
                let list = crate::ty::map_list(list, |t| self.normalize(t, origin));
                Ty::new(TyKind::Tuple(list))
            }
            TyKind::Adt(adt, list) => {
                let list = crate::ty::map_list(list, |t| self.normalize(t, origin));
                Ty::new(TyKind::Adt(adt, list))
            }
            TyKind::Closure(id, list) => {
                let list = crate::ty::map_list(list, |t| self.normalize(t, origin));
                Ty::new(TyKind::Closure(id, list))
            }
            TyKind::Opaque(opaque) => {
                let args = crate::ty::map_list(opaque.args, |t| self.normalize(t, origin));
                Ty::opaque(crate::OpaqueTy { args, ..opaque })
            }
            TyKind::Ref(m, t) => Ty::new(TyKind::Ref(m, self.normalize(t, origin))),
            TyKind::RawPtr(m, t) => Ty::raw_ptr(m, self.normalize(t, origin)),
            TyKind::Array(t, len) => {
                Ty::array_of(self.normalize(t, origin), self.normalize(len, origin))
            }
            TyKind::Slice(t) => Ty::slice(self.normalize(t, origin)),
            TyKind::FnDef(_) | TyKind::FnPtr(_) => ty.map_fn(|t| self.normalize(t, origin)),
            TyKind::Dynamic(d) => Ty::new(TyKind::Dynamic(d.map(|t| self.normalize(t, origin)))),
            _ => ty,
        }
    }

    /// `ty`, shallowly resolved, with what a reference points to
    /// resolved too: enough to tell `&[T; N]`.
    pub(super) fn shallow_ref(&mut self, ty: Ty) -> Ty {
        match self.shallow(ty).kind() {
            TyKind::Ref(m, pointee) => Ty::new(TyKind::Ref(m, self.shallow(pointee))),
            _ => self.shallow(ty),
        }
    }

    /// What `alias` is, if a bound in scope or one `impl` block says.
    fn try_normalize(&mut self, alias: AliasTy, origin: TextRange) -> Option<Ty> {
        // A `Self` not known yet is ambiguous: a bound in scope must not
        // decide what it is.
        if let TyKind::Infer(var) = self.shallow(alias.args[0]).kind()
            && !self.unknown(var).0
            && !self.float_var(var)
        {
            return None;
        }
        let target = Ty::alias(alias);
        let receiver = self.known(alias.args[0]);
        let mut caller_match = None;
        let mut shared_output = false;
        let implied = match self.shallow(alias.args[0]).kind() {
            TyKind::Alias(outer) => flux_solve::traits::alias_projections(self.sigs, outer),
            TyKind::Opaque(opaque) => flux_solve::traits::opaque_projections(self.sigs, opaque),
            TyKind::Dynamic(d) => {
                let ty = self.shallow(alias.args[0]);
                flux_solve::traits::dyn_projections(self.items, self.sigs, ty, d)
            }
            _ => Vec::new(),
        };
        let candidates: Vec<_> = (self.env_projections.iter().copied())
            .chain(implied)
            .filter(|p| p.alias.trait_ == alias.trait_ && p.alias.name == alias.name)
            .collect();
        for p in candidates {
            // Canonicalizing a tautology's inputs must not turn it into a
            // rewrite back to the same projection under its original key.
            if p.ty == target || p.ty == Ty::alias(p.alias) {
                continue;
            }
            let key = p.alias.map_args(|ty| self.known(ty));
            let key = if key
                .args
                .iter()
                .chain(key.family_args)
                .any(|ty| ty.has_aliases() || ty.has_opaques())
            {
                // Canonicalize in the same caller environment as the target.
                // A possible blanket impl must not replace an abstract owner
                // established by a where clause (notably &mut T: IntoIterator).
                let proof = flux_solve::traits::RigidSolver::new(
                    self.items,
                    self.sigs,
                    &self.param_env,
                    &self.env_projections,
                    &self.unsized_params,
                );
                let canonical = key.map_args(|ty| proof.normalize_ty(ty, None));
                // A caller equality can turn an implied output into its
                // own input, as with IntoIter::Item after IntoIter becomes I.
                // Check this with the written equalities before rewriting.
                if canonical != key
                    && p.ty.has_aliases()
                    && flux_solve::traits::RigidSolver::new(
                        self.items,
                        self.sigs,
                        &self.param_env,
                        &self.caller_projections,
                        &self.unsized_params,
                    )
                    .normalize_ty(p.ty, Some(canonical))
                        == Ty::alias(canonical)
                {
                    continue;
                }
                canonical
            } else {
                key
            };
            // A caller equality on one receiver cannot fix unknown parts of
            // a different receiver. Argument inference may select an impl
            // for that type with an entirely different associated output.
            if receiver.has_infer() && key.args[0] != receiver {
                continue;
            }
            if !self.probe(|cx| cx.unify(Ty::alias(key), target)) {
                continue;
            }
            if !target.has_infer() {
                self.unify(Ty::alias(key), target);
                return Some(p.ty);
            }
            // Two caller bounds can give the same output for different
            // input types. Keep the inputs open for the call arguments.
            if let Some((first_key, output)) = caller_match {
                if key != first_key {
                    if p.ty != output || p.ty.has_infer() {
                        return None;
                    }
                    shared_output = true;
                }
            } else {
                caller_match = Some((key, p.ty));
            }
        }
        if let Some((key, output)) = caller_match {
            if !shared_output {
                self.unify(Ty::alias(key), target);
            }
            return Some(output);
        }
        // An associated-type declaration can constrain this output on the
        // right side: T::IntoIter::Item = T::Item. When IntoIter is I and
        // I::Item is independently char, that also establishes T::Item.
        // Exclude every reverse edge before proving its left side, so the
        // equality cannot supply its own answer or resolve a competing cycle.
        let reverse: Vec<_> = self
            .env_projections
            .iter()
            .copied()
            .filter(|p| p.ty == target && p.alias != alias && !p.is_tautology())
            .collect();
        if !target.has_infer() && !reverse.is_empty() {
            let independent: Vec<_> = self
                .env_projections
                .iter()
                .copied()
                .filter(|p| p.ty != target)
                .collect();
            let proof = flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                &self.param_env,
                &independent,
                &self.unsized_params,
            );
            let answers: Vec<_> = reverse
                .iter()
                .map(|p| proof.normalize_ty(Ty::alias(p.alias), None))
                .collect();
            if let Some(&answer) = answers.first()
                && !answer.has_aliases()
                && !answer.has_infer()
                && !answer.has_error()
                && !answer.has_opaques()
                && crate::regions::slots(self.items, answer) == 0
                && answers.iter().all(|&other| other == answer)
            {
                return Some(answer);
            }
        }
        let self_ty = self.shallow(alias.args[0]);
        if let TyKind::Infer(var) = self_ty.kind()
            && !self.unknown(var).0
            && !self.float_var(var)
        {
            return None;
        }
        if matches!(
            self_ty.kind(),
            TyKind::Closure(..) | TyKind::FnDef(_) | TyKind::FnPtr(_)
        ) {
            let alias = AliasTy {
                args: Ty::list(&[&[self_ty][..], &alias.args[1..]].concat()),
                ..alias
            };
            if let Some(output) = flux_solve::traits::closure_output(self.items, alias) {
                return Some(output);
            }
        }
        let pred = Predicate {
            self_ty,
            trait_ref: TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: Ty::list(&alias.args[1..]),
            },
        };
        // A written where-clause candidate keeps its output abstract even
        // for a compound Self such as UInt<U, B>. A merely matching blanket
        // impl cannot replace it or supply that impl's unmet prerequisites.
        let alias_bounds = self.alias_bounds(self_ty);
        let bounds: Vec<_> = self
            .param_env
            .iter()
            .chain(&alias_bounds)
            .copied()
            .filter(|p| p.trait_ref.trait_ == alias.trait_)
            .collect();
        let open = alias
            .args
            .iter()
            .any(|ty| ty.has_params() || ty.has_aliases() || ty.has_infer())
            || matches!(self_ty.kind(), TyKind::Opaque(_) | TyKind::Dynamic(_));
        if open
            && bounds
                .into_iter()
                .any(|p| self.probe(|cx| cx.unify_predicates(p, pred)))
            && (matches!(self_ty.kind(), TyKind::Opaque(_))
                || flux_solve::traits::select_definite_impl_in(
                    self.items,
                    self.sigs,
                    pred,
                    &self.unsized_params,
                )
                .is_none())
        {
            return None;
        }
        let impls = self.candidate_impls(alias.trait_, self_ty);
        let found: Vec<ImplId> = impls
            .filter(|&imp| self.probe(|cx| cx.unify_impl(imp, pred).is_some()))
            .collect();
        let found = if found.len() > 1 {
            self.winnow(found, pred)
        } else {
            found
        };
        let [imp] = found.as_slice() else {
            return None;
        };
        let args = self.unify_impl(*imp, pred)?;
        self.register_impl_projections(*imp, &args);
        if self.undo_floor.is_none()
            && self.register_normalize_predicates
            && let Some(nested) = self.sigs.impl_predicates.get(*imp)
        {
            let key = (
                *imp,
                Predicate {
                    self_ty: self.shallow(pred.self_ty),
                    trait_ref: TraitRef {
                        args: crate::ty::map_list(pred.trait_ref.args, |t| self.shallow(t)),
                        ..pred.trait_ref
                    },
                },
            );
            if self.registered_impl_predicates.insert(key) {
                for p in nested.iter() {
                    self.register(p.subst(&args), origin, ObligationKind::Bound);
                }
            }
        }
        flux_solve::traits::instantiate_impl_type(self.sigs, *imp, alias, &args)
    }

    /// What the bounds of `impl` block `imp`, used with generic arguments
    /// `args`, say associated types are: `B` in `impl<B, I, F> Iterator
    /// for Map<I, F> where F: FnMut(I::Item) -> B` is what `F` returns.
    fn register_impl_projections(&mut self, imp: ImplId, args: &[Ty]) {
        let projections = self.sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        if projections.is_empty() {
            return;
        }
        let mut args = args;
        // Normalizing a projection can select the same impl through its
        // output and through its bounds (for example a chain's Item).
        // Keep one copy of its equalities after the arguments are known.
        // Probes roll back their pending equalities and inference variables.
        if self.undo_floor.is_none()
            && self.stable_solver_env()
            && !args.iter().any(|&ty| self.has_unresolved(ty))
        {
            let known = crate::ty::map_list(args, |ty| self.known(ty));
            if known.iter().all(|ty| !ty.has_infer() && !ty.has_error()) {
                if !self.registered_impl_projections.insert((imp, known)) {
                    return;
                }
                args = known;
            }
        }
        for &p in projections {
            self.register_projection(p.subst(args), TextRange::default());
        }
    }

    /// For a type written in a body as `written`, at `range`,
    /// `<S as Tr>::Out` needs `S: Tr`, which rustc reports at `S`.
    pub(super) fn require_alias_traits(
        &mut self,
        ty: Ty,
        written: Option<&flux_hir::TypeRef>,
        range: TextRange,
    ) {
        use flux_hir::TypeRef;
        match ty.kind() {
            TyKind::Alias(alias) => {
                let pred = Predicate {
                    self_ty: alias.args[0],
                    trait_ref: TraitRef {
                        trait_: alias.trait_,
                        name: alias.trait_name,
                        args: Ty::list(&alias.args[1..]),
                    },
                };
                let qself = match written {
                    Some(TypeRef::Path(path)) => path.qself.as_deref(),
                    _ => None,
                };
                self.register(
                    pred,
                    qself.map_or(range, |q| q.ty_range),
                    ObligationKind::Bound,
                );
                let requirements =
                    flux_solve::traits::family_requirements(self.items, self.sigs, alias);
                for predicate in requirements.predicates {
                    self.register(predicate, range, ObligationKind::Bound);
                }
                for projection in requirements.projections {
                    self.register_projection(projection, range);
                }
                let trait_args = qself
                    .and_then(|q| q.trait_.as_ref()?.args.last()?.as_ref())
                    .map_or(&[][..], |a| &a.types);
                for (i, &a) in alias.args.iter().enumerate() {
                    let part = match i {
                        0 => qself.map(|q| &q.ty),
                        _ => trait_args.get(i - 1),
                    };
                    self.require_alias_traits(a, part, range);
                }
                let family_parts = match written {
                    Some(TypeRef::Path(path)) => path
                        .args
                        .last()
                        .and_then(Option::as_ref)
                        .map_or(&[][..], |a| &a.types),
                    _ => &[],
                };
                for (i, &arg) in alias.family_args.iter().enumerate() {
                    self.require_alias_traits(arg, family_parts.get(i), range);
                }
            }
            TyKind::Tuple(list) | TyKind::Adt(_, list) => {
                let parts = match written {
                    Some(TypeRef::Tuple(elements)) => &elements[..],
                    Some(TypeRef::Path(path)) => path
                        .args
                        .last()
                        .and_then(Option::as_ref)
                        .map_or(&[][..], |a| &a.types),
                    _ => &[],
                };
                for (i, &t) in list.iter().enumerate() {
                    self.require_alias_traits(t, parts.get(i), range);
                }
            }
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                let pointee = match written {
                    Some(
                        TypeRef::Ref { pointee, .. }
                        | TypeRef::Ptr { pointee, .. }
                        | TypeRef::Array { elem: pointee, .. }
                        | TypeRef::Slice(pointee),
                    ) => Some(&**pointee),
                    _ => None,
                };
                self.require_alias_traits(t, pointee, range);
            }
            TyKind::FnPtr(sig) => {
                for &t in sig.inputs_output {
                    self.require_alias_traits(t, None, range);
                }
            }
            _ => {}
        }
    }

    /// Once the body is inferred: integer and float variables in
    /// waiting obligations take their default, and what still waits is
    /// reported.
    pub(super) fn finish_obligations(&mut self, reported: &mut FxHashSet<crate::ty::InferVar>) {
        self.stalled.take_all(&mut self.obligations);
        self.select_obligations();
        self.stalled.take_all(&mut self.obligations);
        let pending = self.obligations.clone();
        for ob in &pending {
            let mut vars = Vec::new();
            self.numeric_vars(ob.pred.self_ty, &mut vars);
            for &arg in ob.pred.trait_ref.args {
                self.numeric_vars(arg, &mut vars);
            }
            for var in vars {
                let default = if self.float_var(var) {
                    Ty::float(crate::FloatTy::F64)
                } else {
                    Ty::int(IntTy::I32)
                };
                self.set_var(var, super::VarValue::Known(default));
            }
        }
        self.select_obligations();
        self.stalled.take_all(&mut self.obligations);
        // As in rustc, a body with errors, or with values of types that
        // are (from its signature or a struct's), reports no ambiguity:
        // what is unknown is likely so because of them.
        let tainted = !self.diagnostics.is_empty()
            || self.expr_types.iter().any(|(_, &t)| t == Ty::ERROR)
            || self.pat_types.iter().any(|(_, &t)| t == Ty::ERROR)
            || self.expected.iter().any(|(_, &t)| t == Ty::ERROR);
        self.tainted = tainted;
        for ob in std::mem::take(&mut self.obligations) {
            if tainted {
                continue;
            }
            let self_ty = self.shallow(ob.pred.self_ty);
            let mut unknown = Vec::new();
            self.unknown_vars(self_ty, &mut unknown);
            if unknown.iter().any(|v| reported.contains(v)) {
                continue;
            }
            reported.extend(unknown.iter().copied());
            match ob.kind {
                ObligationKind::TraitCall { range, constant }
                    if matches!(self_ty.kind(), TyKind::Infer(_)) =>
                {
                    let message = if constant {
                        "cannot refer to the associated constant on trait without specifying the corresponding `impl` type"
                    } else {
                        "cannot call associated function on trait without specifying the corresponding `impl` type"
                    };
                    self.error(range, message);
                }
                _ => self.error(ob.range, "type annotations needed"),
            }
        }
    }

    /// The unknown integer and float variables in `ty`.
    fn numeric_vars(&mut self, ty: Ty, out: &mut Vec<crate::ty::InferVar>) {
        let ty = self.shallow(ty);
        match ty.kind() {
            TyKind::Infer(var) if self.unknown(var).0 || self.float_var(var) => {
                out.push(self.root(var))
            }
            TyKind::Tuple(list) | TyKind::Adt(_, list) | TyKind::Closure(_, list) => {
                for &t in list {
                    self.numeric_vars(t, out);
                }
            }
            TyKind::Alias(alias) => {
                for &t in alias.args.iter().chain(alias.family_args) {
                    self.numeric_vars(t, out);
                }
            }
            TyKind::Opaque(opaque) => {
                for &t in opaque.args {
                    self.numeric_vars(t, out);
                }
            }
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.numeric_vars(t, out)
            }
            TyKind::FnDef(_) | TyKind::FnPtr(_) => {
                for t in ty.children() {
                    self.numeric_vars(t, out);
                }
            }
            _ => {}
        }
    }

    fn report_unmet(&mut self, ob: Obligation) {
        let sized =
            self.items.traits[ob.root.trait_ref.trait_].lang == Some(flux_intern::sym::sized);
        let message = match ob.kind {
            _ if sized => format!(
                "the size for values of type `{}` cannot be known at compilation time",
                self.describe(ob.root.self_ty)
            ),
            ObligationKind::Operator { op, lhs, rhs } => {
                let (lhs, rhs) = (self.describe(lhs), self.describe(rhs));
                match op {
                    Op::Binary(op) => super::binary_error(op, &lhs, &rhs),
                    Op::Unary(op) => {
                        let text = if op == flux_hir::UnaryOp::Neg {
                            "-"
                        } else {
                            "!"
                        };
                        format!("cannot apply unary operator `{text}` to type `{lhs}`")
                    }
                }
            }
            ObligationKind::QuestionMark { target } => {
                format!(
                    "`?` couldn't convert the error to `{}`",
                    self.describe(target)
                )
            }
            ObligationKind::ItemBounds { what, name, ty } => {
                format!(
                    "the {what} `{name}` exists for {}, but its trait bounds were not satisfied",
                    self.describe_kind(ty)
                )
            }
            _ => {
                let path = self.trait_path(ob.root.trait_ref.trait_);
                crate::traits::unmet_message(self.items, ob.root, &mut |t| self.describe(t), &path)
            }
        };
        if self.reported_unmet.insert((ob.range, message.clone())) {
            self.error(ob.range, message);
        }
        // The associated types of the bound that failed are errors, as
        // rustc's normalization makes them, not types to ask for.
        let self_ty = self.shallow(ob.pred.self_ty);
        let pending = std::mem::take(&mut self.projections);
        for p in pending {
            if p.alias.trait_ == ob.pred.trait_ref.trait_
                && self.shallow(p.alias.self_ty()) == self_ty
            {
                if let TyKind::Infer(var) = self.shallow(p.var).kind() {
                    self.bind_var(var, Ty::ERROR);
                }
            } else {
                self.projections.push(p);
            }
        }
    }

    /// `S: Tr<A>`, as rustc shows a bound in messages.
    fn describe_predicate(&mut self, p: Predicate) -> String {
        let args: Vec<String> = p.trait_ref.args.iter().map(|&a| self.describe(a)).collect();
        let args = if args.is_empty() {
            String::new()
        } else {
            format!("<{}>", args.join(", "))
        };
        let path = self.trait_path(p.trait_ref.trait_);
        format!("{}: {path}{args}", self.describe(p.self_ty))
    }

    /// A trait as rustc names it in messages: by its path from the crate
    /// root (`m::Tr`) if it is the program's, else by its name.
    fn trait_path(&self, t: TraitId) -> String {
        let items = self.items;
        let data = &items.traits[t];
        let module = data.loc.module;
        if !items.in_main_crate(module) || items.modules[module].parent.is_none() {
            return data.name.to_string();
        }
        let path = items.module_path(module);
        let path = path.strip_prefix("crate::").unwrap_or(&path);
        format!("{path}::{}", data.name)
    }

    /// "struct `S`", "reference `&S`", "type parameter `T`", ...: a type
    /// as rustc's method errors name it.
    pub(super) fn describe_kind(&mut self, ty: Ty) -> String {
        let kind = match self.shallow(ty).kind() {
            TyKind::Adt(adt, _) if self.sigs.is_enum(adt.strukt) => "enum",
            TyKind::Adt(..) => "struct",
            TyKind::Ref(..) => "reference",
            TyKind::Tuple(_) => "tuple",
            TyKind::Param(_) => "type parameter",
            TyKind::Opaque(_) => "opaque type",
            TyKind::RawPtr(..) => "raw pointer",
            TyKind::Array(..) => "array",
            TyKind::Slice(_) => "slice",
            _ => "type",
        };
        format!("{kind} `{}`", self.describe(ty))
    }

    /// The bounds associated type `ty` has by its trait's declaration, if
    /// it is one, as [`flux_solve::traits::alias_bounds`].
    fn alias_bounds(&mut self, ty: Ty) -> Vec<Predicate> {
        let ty = self.known(ty);
        if let TyKind::Alias(alias) = ty.kind() {
            let owner = flux_solve::traits::alias_predicate(alias);
            let proof = flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                &self.param_env,
                &self.env_projections,
                &self.unsized_params,
            );
            if proof.holds(owner, &mut Vec::new()) {
                return flux_solve::traits::alias_bounds(self.sigs, &[owner], ty);
            }
        }
        flux_solve::traits::alias_bounds(self.sigs, &self.param_env, ty)
    }

    /// Erased membership is one proof only when its caller equalities agree.
    /// Declaration equalities are intentionally absent here: Rust permits a
    /// where-clause to shadow an associated-type declaration assumption.
    fn compatible_caller_projections(
        &mut self,
        pred: Predicate,
        name: Option<Symbol>,
        normalize_rhs: bool,
    ) -> bool {
        if self.caller_projections.is_empty() {
            return true;
        }
        let projections = self.caller_projections.clone();
        // Compare only the key components, using caller equalities. Do not
        // normalize the constrained projection itself or import declaration
        // equalities into the caller proof's identity.
        let self_ty = self.caller_proof_key(&projections, pred.self_ty);
        let args = crate::ty::map_list(pred.trait_ref.args, |ty| {
            self.caller_proof_key(&projections, ty)
        });
        let mut seen: Vec<(crate::Projection, bool)> = Vec::new();
        for &p in &*projections {
            if name.is_some_and(|name| name != p.alias.name)
                || p.alias.trait_ != pred.trait_ref.trait_
                || self.caller_proof_key(&projections, p.alias.args[0]) != self_ty
                || p.alias.args.len() != 1 + pred.trait_ref.args.len()
                || !p.alias.args[1..]
                    .iter()
                    .zip(args)
                    .all(|(&a, &b)| self.caller_proof_key(&projections, a) == b)
            {
                continue;
            }
            // Only relax a tautology whose own key changes. The reverse
            // orientation still needs the guarded RHS comparison.
            let tautology = p.is_tautology()
                && p.alias
                    .args
                    .iter()
                    .chain(p.alias.family_args)
                    .any(|&ty| self.caller_proof_key(&projections, ty) != ty);
            let family_args = crate::ty::map_list(p.alias.family_args, |ty| {
                self.caller_proof_key(&projections, ty)
            });
            for &(previous, previous_tautology) in &seen {
                if previous.alias.name != p.alias.name
                    || previous.alias.owner_lifetimes != p.alias.owner_lifetimes
                    || previous.alias.family_lifetimes != p.alias.family_lifetimes
                    || crate::ty::map_list(previous.alias.family_args, |ty| {
                        self.caller_proof_key(&projections, ty)
                    }) != family_args
                {
                    continue;
                }
                // A written A = A adds no constraint when distinct raw keys
                // merge. Keep checking same-key cycles, and every real RHS:
                // a tautology must not hide a later incompatible equality.
                if p.alias != previous.alias && (tautology || previous_tautology) {
                    continue;
                }
                // Normalizing a written caller RHS needs a unique projection
                // candidate before the environment itself is normalized. Two
                // different answers (A = B and A = u8) cannot establish that
                // uniqueness by using another equality to turn B into u8.
                // Output compatibility can compare the normalized answers;
                // caller RHS validity is an independent prerequisite.
                if !normalize_rhs && previous.ty != p.ty {
                    return false;
                }
                // Normalize the right sides, never the constrained projection:
                // normalizing that would simply choose one winning equality.
                // Probe rolls inference back; generic parameters remain rigid.
                if !self.probe(|cx| {
                    let a = flux_solve::traits::normalize_projection_rhs(
                        cx.items,
                        cx.sigs,
                        &cx.env_projections,
                        previous,
                    );
                    let b = flux_solve::traits::normalize_projection_rhs(
                        cx.items,
                        cx.sigs,
                        &cx.env_projections,
                        p,
                    );
                    cx.unify(a, b)
                }) {
                    return false;
                }
            }
            seen.push((p, tautology));
        }
        true
    }

    fn caller_proof_key(&mut self, projections: &[crate::Projection], ty: Ty) -> Ty {
        let ty = self.known(ty);
        flux_solve::traits::normalize(self.items, self.sigs, projections, ty)
    }

    /// Follow the output before normalization erases which equalities it uses.
    /// Caller equalities shadow declaration assumptions here just as they do
    /// in proof compatibility. Follow every competing RHS, including aliases
    /// nested in tuples, arrays, references and generic type arguments.
    fn compatible_const_output(&mut self, output: Ty) -> bool {
        if self.caller_projections.is_empty() {
            return true;
        }
        let caller = self.caller_projections.clone();
        let env = self.env_projections.clone();
        // The projections written on a caller equality's RHS must themselves
        // have a coherent proof, independently of the selected output. This
        // retains the guarded check for recursive constraints and ambiguous
        // cross-trait RHS values without rejecting unused concrete conflicts.
        // Keep caller provenance: declaration assumptions may be shadowed.
        let mut pending: Vec<_> = caller.iter().map(|p| (p.ty, 0, true)).collect();
        pending.push((output, 0, false));
        let mut seen = FxHashSet::default();
        while let Some((ty, depth, caller_rhs)) = pending.pop() {
            let ty = self.known(ty);
            if !ty.has_aliases() || !seen.insert((ty, caller_rhs)) {
                continue;
            }
            // Stored RHS types and their structural children form a finite
            // graph. Only fallback normalization can generate new types (for
            // example an expanding impl cycle), so only it spends the budget.
            pending.extend(ty.children().map(|ty| (ty, depth, caller_rhs)));
            let TyKind::Alias(alias) = ty.kind() else {
                continue;
            };
            let pred = Predicate {
                self_ty: alias.self_ty(),
                trait_ref: TraitRef {
                    trait_: alias.trait_,
                    name: self.items.traits[alias.trait_].name,
                    args: &alias.args[1..],
                },
            };
            if !self.compatible_caller_projections(pred, Some(alias.name), !caller_rhs) {
                return false;
            }
            let key = alias.map_args(|ty| self.caller_proof_key(&caller, ty));
            let mut found = false;
            for projections in [&caller, &env] {
                for p in projections.iter() {
                    if p.alias.trait_ == key.trait_
                        && p.alias.name == key.name
                        && p.alias.map_args(|ty| self.caller_proof_key(&caller, ty)) == key
                    {
                        pending.push((p.ty, depth, caller_rhs));
                        found = true;
                    }
                }
                if found {
                    break;
                }
            }
            if !found {
                let normalized = self.caller_proof_key(&caller, ty);
                if normalized != ty {
                    if depth == 64 {
                        return false;
                    }
                    pending.push((normalized, depth + 1, caller_rhs));
                }
            }
        }
        true
    }

    // Resolve the closure owner hidden behind the coroutine constructor's C
    // inference variable. Captures may remain open; no witness is invented.
    // Other goals keep the existing root-only inference fast path.
    fn coroutine_auto_trait_type(&mut self, ty: Ty, trait_: TraitId) -> Ty {
        let ty = self.shallow(ty);
        if self.items.traits[trait_]
            .lang
            .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            && matches!(ty.kind(), TyKind::Adt(adt, _) if flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine"))
        {
            self.known(ty)
        } else {
            ty
        }
    }

    fn unresolved_coroutine_capture(&self, ty: Ty, trait_: TraitId) -> bool {
        self.items.traits[trait_]
            .lang
            .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            && matches!(ty.kind(), TyKind::Adt(adt, args)
                if flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine")
                    && args.first().is_some_and(|capture| matches!(capture.kind(), TyKind::Infer(_))))
    }

    pub(super) fn unique_trait_argument(&mut self, goal: Predicate, argument: Ty) -> Option<Ty> {
        let mut output = None;
        self.probe(|cx| {
            if matches!(cx.select_predicate(goal, None), Selection::Met(_)) {
                let chosen = cx.known(argument);
                if !chosen.has_infer() && !chosen.has_error() {
                    output = Some(chosen);
                }
            }
            output.is_some()
        });
        output
    }

    /// Whether one bound or impl is for `pred`, unifying with it and with
    /// those its own bounds select; call it in a probe.
    pub(super) fn selects(&mut self, pred: Predicate) -> bool {
        let Selection::Met(mut pending) = self.select_predicate(pred, None) else {
            return false;
        };
        let mut steps = 0;
        while let Some(bound) = pending.pop() {
            if steps >= 64 {
                break;
            }
            steps += 1;
            match self.select_predicate(bound, None) {
                Selection::Met(more) => pending.extend(more),
                Selection::Ambiguous => {}
                Selection::Unmet => return false,
            }
        }
        true
    }

    fn select_predicate(&mut self, pred: Predicate, const_output: Option<Ty>) -> Selection {
        #[cfg(test)]
        tests::step();
        let self_ty = self.shallow(pred.self_ty);
        if self_ty == Ty::ERROR || pred.trait_ref.args.contains(&Ty::ERROR) {
            return Selection::Met(Vec::new());
        }
        if let TyKind::Infer(var) = self_ty.kind()
            && !self.unknown(var).0
            && !self.float_var(var)
        {
            return Selection::Ambiguous;
        }
        let t = pred.trait_ref.trait_;
        if self.unresolved_coroutine_capture(self_ty, t) {
            return Selection::Ambiguous;
        }
        if flux_solve::traits::is_auto_trait(self.items, t)
            && matches!(self_ty.kind(), TyKind::Infer(_))
        {
            return Selection::Ambiguous;
        }
        // Every type is sized but slices, `str`, a trait's `Self` and
        // `?Sized` parameters, unless a bound says they are.
        let lang = self.items.traits[t].lang;
        if lang == Some(flux_intern::sym::sized) {
            let tail = self.structural_tail(self_ty);
            if let TyKind::Infer(var) = tail.kind()
                && !self.unknown(var).0
                && !self.float_var(var)
            {
                return Selection::Ambiguous;
            }
            return if self.is_unsized(self_ty) {
                Selection::Unmet
            } else {
                Selection::Met(Vec::new())
            };
        }
        // All possible types of a numeric inference variable are Copy. A
        // caller bound on one integer or float must not pick its type.
        if lang == Some(flux_intern::sym::copy) && matches!(self_ty.kind(), TyKind::Infer(_)) {
            return Selection::Met(Vec::new());
        }
        if flux_solve::traits::is_builtin_trait(self.items, t, self_ty) {
            return Selection::Met(Vec::new());
        }
        // Other traits than the `Fn` family, `Copy` and `Clone` hold of
        // a closure through blanket `impl` blocks (`impl<F: FnMut(char)
        // -> bool> Pattern for F`), as for any type.
        if let TyKind::Closure(_, args) = self_ty.kind()
            && !matches!(
                flux_solve::traits::closure_goal(self.items, t, args),
                flux_solve::traits::ClosureGoal::No
            )
        {
            return self.select_closure(pred);
        }
        if let Some(found) = flux_solve::traits::fn_goal(self.items, t, self_ty) {
            let params = pred.trait_ref.args.first().copied().unwrap_or(Ty::ERROR);
            return match found {
                flux_solve::traits::ClosureGoal::Fn(_, expected)
                    if self.unify_callable_types(params, expected) =>
                {
                    Selection::Met(Vec::new())
                }
                _ => Selection::Unmet,
            };
        }
        let mut env: Vec<Predicate> = self
            .param_env
            .iter()
            .filter(|p| p.trait_ref.trait_ == t)
            .copied()
            .collect();
        let alias_bounds = self.alias_bounds(self_ty);
        // A declaration bound can also be implied by an explicit bound:
        // `I::IntoIter: ExactSizeIterator` and `IntoIterator::IntoIter`
        // both supply the same `Iterator` predicate. These are one proof
        // of trait membership, not competing candidates. Associated
        // equalities remain separate projections, with explicit bounds
        // taking precedence during normalization. Keep distinct trait
        // arguments intact; caller equalities are checked before accepting
        // a merged proof.
        for p in alias_bounds.into_iter().filter(|p| p.trait_ref.trait_ == t) {
            if !env.contains(&p) {
                env.push(p);
            }
        }
        let mut bounds: Vec<Predicate> = env
            .into_iter()
            .filter(|&p| self.probe(|cx| cx.unify_caller_predicate(p, pred)))
            .collect();
        if bounds.len() > 1 {
            let caller = self.caller_projections.clone();
            let receiver = self.known(pred.self_ty);
            let mut keys = FxHashSet::default();
            bounds.retain(|p| {
                // Equal caller-proven input keys describe one membership,
                // even when written as P<u8> and P<U::X>. Keep the raw
                // candidate for the independent source/RHS proof below.
                // Inference variables cannot establish this equivalence.
                let self_ty = self.caller_proof_key(&caller, p.self_ty);
                let self_ty = if self.caller_receiver_matches(self_ty, receiver) {
                    receiver
                } else {
                    self_ty
                };
                let key = Predicate {
                    self_ty,
                    trait_ref: TraitRef {
                        args: crate::ty::map_list(p.trait_ref.args, |ty| {
                            self.caller_proof_key(&caller, ty)
                        }),
                        ..p.trait_ref
                    },
                };
                let stable = std::iter::once(key.self_ty)
                    .chain(key.trait_ref.args.iter().copied())
                    .all(|ty| !ty.has_infer() && !ty.has_error() && !ty.has_opaques());
                !stable || keys.insert(key)
            });
        }
        match bounds.as_slice() {
            [bound] => {
                let compatible = match const_output {
                    Some(output) => self.compatible_const_output(output),
                    None => self.compatible_caller_projections(*bound, None, true),
                };
                if !compatible {
                    return Selection::Ambiguous;
                }
                self.unify_caller_predicate(*bound, pred);
                return Selection::Met(Vec::new());
            }
            [] => {}
            _ => return Selection::Ambiguous,
        }
        let impls = self.candidate_impls(t, self_ty);
        let found: Vec<ImplId> = impls
            .filter(|&imp| self.probe(|cx| cx.unify_impl(imp, pred).is_some()))
            .collect();
        let found = if found.len() > 1 {
            self.winnow(found, pred)
        } else {
            found
        };
        match found.as_slice() {
            [] => flux_solve::traits::auto_trait_requirements(
                self.items,
                self.sigs,
                Predicate { self_ty, ..pred },
            )
            .map_or(Selection::Unmet, Selection::Met),
            &[imp] => {
                let args = self.unify_impl(imp, pred).expect("probed");
                self.register_impl_projections(imp, &args);
                if self.undo_floor.is_none() {
                    let key = (
                        imp,
                        Predicate {
                            self_ty,
                            trait_ref: TraitRef {
                                args: crate::ty::map_list(pred.trait_ref.args, |t| self.shallow(t)),
                                ..pred.trait_ref
                            },
                        },
                    );
                    self.registered_impl_predicates.insert(key);
                }
                let nested = self.sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
                Selection::Met(nested.iter().map(|p| p.subst(&args)).collect())
            }
            _ => Selection::Ambiguous,
        }
    }

    /// Of several blocks that may be for `pred`, those whose bounds may
    /// hold: the others are no candidates, as rustc's winnowing has it.
    fn winnow(&mut self, found: Vec<ImplId>, pred: Predicate) -> Vec<ImplId> {
        found
            .into_iter()
            .filter(|&imp| {
                self.probe(|cx| {
                    let Some(args) = cx.unify_impl(imp, pred) else {
                        return false;
                    };
                    cx.infer_impl_projection_outputs(imp, &args);
                    let nested = cx.sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
                    nested
                        .iter()
                        .all(|p| cx.seed_callable_impl_inputs(p.subst(&args)))
                        && nested.iter().all(|p| {
                            let p = cx.normalize_predicate(p.subst(&args), TextRange::default());
                            let args: Vec<Ty> = p.trait_ref.args.to_vec();
                            cx.may_hold(p.self_ty, p.trait_ref.trait_, Some(&args), 1)
                        })
                        && cx.impl_projection_bounds_possible(imp, &args)
                })
            })
            .collect()
    }

    /// Within a candidate probe, a known callable fixes the input tuple of
    /// its Fn bound. Other bounds can then rule out that tuple's types even
    /// when they preceded the Fn bound in the source.
    fn seed_callable_impl_inputs(&mut self, bound: Predicate) -> bool {
        let trait_ = bound.trait_ref.trait_;
        if crate::fn_trait_kind(self.items, trait_).is_none() {
            return true;
        }
        let Some(&input) = bound.trait_ref.args.first() else {
            return true;
        };
        let input = self.known(input);
        if input.has_aliases() {
            return true;
        }
        let mut callable = self.shallow(bound.self_ty);
        while let TyKind::Ref(_, inner) = callable.kind() {
            callable = self.shallow(inner);
        }
        let goal = match callable.kind() {
            TyKind::Closure(_, args) => flux_solve::traits::closure_goal(self.items, trait_, args),
            TyKind::Opaque(opaque) => {
                let mut inputs = flux_solve::traits::opaque_bounds(self.sigs, opaque)
                    .into_iter()
                    .filter(|p| p.self_ty == callable && p.trait_ref.trait_ == trait_)
                    .filter_map(|p| p.trait_ref.args.first().copied());
                // The declared callable bound can distinguish candidates
                // whose argument tuples have the same length.
                let Some(params) = inputs.next() else {
                    return true;
                };
                return !inputs.all(|other| other == params)
                    || self.unify_callable_types(input, params);
            }
            _ => match flux_solve::traits::fn_goal(self.items, trait_, callable) {
                Some(goal) => goal,
                None => return true,
            },
        };
        match goal {
            flux_solve::traits::ClosureGoal::Fn(_, params) => {
                self.unify_callable_types(input, params)
            }
            _ => true,
        }
    }

    fn unify_predicates(&mut self, a: Predicate, b: Predicate) -> bool {
        if a.trait_ref.trait_ != b.trait_ref.trait_ {
            return false;
        }
        // A bound for another receiver is not a candidate. Normalizing its
        // arguments can recurse into the projection we are trying to resolve,
        // as in `L1: Layer<L2::Service>, L2: Layer<S>`.
        if !self.unify(a.self_ty, b.self_ty) {
            return false;
        }
        let mut ok = true;
        for (&x, &y) in a.trait_ref.args.iter().zip(b.trait_ref.args) {
            // Opaque caller bounds can introduce output projections before
            // their inputs are fixed. Preserve their deferred obligations,
            // rather than comparing the raw projection with a concrete goal.
            let x = self.known(x);
            let y = self.known(y);
            if x == y {
                continue;
            }
            let x = self.normalize(x, TextRange::default());
            let y = self.normalize(y, TextRange::default());
            ok &= self.unify(x, y);
        }
        ok
    }

    /// Use a caller bound on a projected receiver, while retaining the
    /// original predicate and its occurrence for the lifetime proof.
    fn caller_receiver(&self, written: Ty, wanted: Ty) -> Ty {
        if written != wanted && written.has_aliases() {
            let output = flux_solve::traits::normalize(
                self.items,
                self.sigs,
                &self.env_projections,
                written,
            );
            // Caller proofs can establish a second spelling of an already
            // known receiver. Keep unconstrained lookups on the ordinary
            // normalization path so they do not commit to a new receiver.
            if output != wanted && self.caller_receiver_matches(written, wanted) {
                return wanted;
            }
            if !output.has_error() {
                return output;
            }
        }
        written
    }

    fn caller_receiver_matches(&self, written: Ty, wanted: Ty) -> bool {
        if written == wanted || wanted.has_infer() || !written.has_aliases() {
            return false;
        }
        flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            &self.param_env,
            &self.env_projections,
            &self.unsized_params,
        )
        .normalize_ty(written, None)
            == wanted
    }

    fn unify_caller_predicate(&mut self, mut bound: Predicate, goal: Predicate) -> bool {
        if bound.self_ty.has_aliases() {
            // Match a declaration bound against the same projection even
            // when the raw goal still names variables solved by inference.
            let written = self.known(bound.self_ty);
            let wanted = self.known(goal.self_ty);
            bound.self_ty = self.caller_receiver(written, wanted);
        }
        self.unify_predicates(bound, goal)
    }

    /// Bind structural inputs in order before normalizing dependent outputs,
    /// such as the second argument of `Flat<F, F::Output>`.
    pub(super) fn unify_impl_type(&mut self, pattern: Ty, actual: Ty, depth: u32) -> bool {
        if depth > 64 {
            return false;
        }
        let pattern = self.shallow(pattern);
        let actual = self.shallow(actual);
        if !pattern.has_aliases() {
            return self.unify(pattern, actual);
        }
        if matches!(pattern.kind(), TyKind::Alias(_)) {
            let pattern = self.known(pattern);
            let actual = self.known(actual);
            if pattern == actual {
                return true;
            }
            let pattern = self.normalize(pattern, TextRange::default());
            return self.unify(pattern, actual);
        }
        let mut all = |xs: &[Ty], ys: &[Ty]| {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(&x, &y)| self.unify_impl_type(x, y, depth + 1))
        };
        match (pattern.kind(), actual.kind()) {
            (TyKind::Adt(a, xs), TyKind::Adt(b, ys)) => a == b && all(xs, ys),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => all(xs, ys),
            (TyKind::Ref(m, x), TyKind::Ref(n, y))
            | (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y)) => {
                m == n && self.unify_impl_type(x, y, depth + 1)
            }
            (TyKind::Slice(x), TyKind::Slice(y)) => self.unify_impl_type(x, y, depth + 1),
            (TyKind::Array(x, n), TyKind::Array(y, m)) => {
                self.unify(n, m) && self.unify_impl_type(x, y, depth + 1)
            }
            _ => self.unify(pattern, actual),
        }
    }

    /// Match shapes before normalizing their projections, just as for Self.
    /// A wholly unknown argument keeps the projection obligations of its pattern.
    fn unify_impl_arguments(&mut self, header: &[Ty], actual: &[Ty]) -> bool {
        header.len() == actual.len()
            && header.iter().zip(actual).all(|(&pattern, &actual)| {
                if matches!(self.shallow(actual).kind(), TyKind::Infer(_)) {
                    let pattern = self.normalize(pattern, TextRange::default());
                    self.unify(pattern, actual)
                } else {
                    self.unify_impl_type(pattern, actual, 0)
                }
            })
    }

    /// Unifies `impl` block `imp`'s header, with new variables for its
    /// parameters, with `pred`: those variables, if it unifies.
    fn unify_impl(&mut self, imp: ImplId, pred: Predicate) -> Option<Vec<Ty>> {
        #[cfg(test)]
        tests::impl_match_step();
        self.unify_impl_header(imp, pred.self_ty, Some(pred.trait_ref.args))
    }

    /// [`Self::unify_impl`], for any trait arguments if `args` is `None`.
    fn unify_impl_header(
        &mut self,
        imp: ImplId,
        actual: Ty,
        args: Option<&[Ty]>,
    ) -> Option<Vec<Ty>> {
        let (Some(&self_ty), Some(&trait_ref)) =
            (self.sigs.impls.get(imp), self.sigs.impl_traits.get(imp))
        else {
            return None;
        };
        // A malformed header is diagnosed where it is written. Its error
        // types must not make an otherwise valid impl appear ambiguous.
        if self_ty.has_error() || trait_ref.args.iter().any(|ty| ty.has_error()) {
            return None;
        }
        let count = self.items.impls[imp].generics.len();
        let vars: Vec<Ty> = (0..count)
            .map(|_| self.new_var(false, TextRange::default()))
            .collect();
        let header = trait_ref.subst(&vars).with_self(self_ty.subst(&vars));
        if !self.unify_impl_type(header.self_ty, actual, 0) {
            return None;
        }
        if let Some(args) = args
            && !self.unify_impl_arguments(header.trait_ref.args, args)
        {
            return None;
        }
        if !self.same_binders(actual, header.self_ty) {
            return None;
        }
        for (&a, &b) in header.trait_ref.args.iter().zip(args.unwrap_or_default()) {
            if !self.same_binders(b, a) {
                return None;
            }
        }
        self.impl_args_sized(imp, &vars).then_some(vars)
    }

    /// [`flux_solve::fn_regions::same_binders`] of `a` and `b`, which accepts
    /// any with unknown parts: those are looked for before resolving all of
    /// a type.
    fn same_binders(&mut self, a: Ty, b: Ty) -> bool {
        if a == b || self.has_unresolved(a) || self.has_unresolved(b) {
            return true;
        }
        let (a, b) = (self.known(a), self.known(b));
        flux_solve::fn_regions::same_binders(self.items, a, b)
    }

    fn has_unresolved(&mut self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        if !ty.has_infer() {
            return false;
        }
        let mut pending = vec![ty];
        while let Some(ty) = pending.pop() {
            let ty = self.shallow(ty);
            if let TyKind::Infer(_) = ty.kind() {
                return true;
            }
            pending.extend(ty.children().filter(|ty| ty.has_infer()));
        }
        false
    }

    /// Whether the arguments `args` of `impl` block `imp` meet its
    /// parameters' implicit `Sized` bounds, as far as they are known.
    pub(super) fn impl_args_sized(&mut self, imp: ImplId, args: &[Ty]) -> bool {
        let params = &self.items.impls[imp].generics.params;
        params
            .iter()
            .zip(args)
            .all(|(p, &a)| p.maybe_unsized || !self.is_unsized(a))
    }

    /// Whether an inherent candidate's impl bounds permit its receiver.
    pub(super) fn inherent_bounds_possible(&mut self, function: FunctionId, target: Ty) -> bool {
        let Some(imp) = self.items.impl_of(function) else {
            return true;
        };
        self.probe(|cx| {
            let vars: Vec<_> = (0..cx.items.impls[imp].generics.len())
                .map(|_| cx.new_var(false, TextRange::default()))
                .collect();
            let pattern = cx.sigs.impls[imp].subst(&vars);
            if !cx.unify_impl_type(pattern, target, 0) || !cx.impl_args_sized(imp, &vars) {
                return false;
            }
            let predicates = cx.sigs.impl_predicates.get(imp).map_or(&[][..], |p| &p[..]);
            predicates.iter().all(|p| {
                let p = p.subst(&vars);
                cx.may_hold(p.self_ty, p.trait_ref.trait_, Some(p.trait_ref.args), 0)
            })
        })
    }

    /// A known projection can determine an otherwise unconstrained impl
    /// parameter before its nested trait bounds are probed.
    fn infer_impl_projection_outputs(&mut self, imp: ImplId, args: &[Ty]) {
        let projections = self.sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        for &projection in projections {
            let args = crate::ty::map_list(args, |ty| self.known(ty));
            let projection = projection.subst(args);
            if !matches!(self.shallow(projection.ty).kind(), TyKind::Infer(_))
                || projection
                    .alias
                    .template_args()
                    .iter()
                    .any(|ty| ty.has_infer() || ty.has_error())
            {
                continue;
            }
            let proof = flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                &self.param_env,
                &self.env_projections,
                &self.unsized_params,
            );
            let goal = flux_solve::traits::alias_predicate(projection.alias);
            if proof.holds(goal, &mut Vec::new()) {
                let output = proof.normalize_ty(Ty::alias(projection.alias), None);
                if !output.has_infer() && !output.has_error() {
                    self.unify(projection.ty, output);
                }
            }
        }
    }

    /// An associated-type mismatch can rule out a candidate after resolving
    /// its output under the caller's bounds, including for rigid parameters.
    fn impl_projection_bounds_possible(&mut self, imp: ImplId, args: &[Ty]) -> bool {
        let projections = self.sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        if projections.is_empty() {
            return true;
        }
        let args = crate::ty::map_list(args, |ty| self.known(ty));
        let cacheable = args.iter().all(|&ty| stable_goal_type(ty)) && self.stable_solver_env();
        if cacheable && let Some(&possible) = self.definite_impl_projection_checks.get(&(imp, args))
        {
            return possible;
        }
        let proof = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            &self.param_env,
            &self.env_projections,
            &self.unsized_params,
        );
        let mut complete = true;
        let mismatches: Vec<_> = projections
            .iter()
            .filter_map(|projection| {
                let projection = projection.subst(args);
                if !projection
                    .alias
                    .args
                    .iter()
                    .chain(projection.alias.family_args)
                    .all(|ty| {
                        !ty.has_infer() && !ty.has_aliases() && !ty.has_opaques() && !ty.has_error()
                    })
                {
                    complete = false;
                    return None;
                }
                let right = proof.normalize_rhs(projection);
                if !stable_goal_type(right) {
                    complete = false;
                    return None;
                }
                let left = proof.normalize_ty(Ty::alias(projection.alias), None);
                let stable = stable_goal_type(left);
                complete &= stable;
                (stable && left != right).then_some((left, right))
            })
            .collect();
        let possible = mismatches
            .into_iter()
            .all(|(left, right)| self.probe(|cx| cx.unify(left, right)));
        // Unknown or cut-off projections remain possible during a probe,
        // but only a complete check or a concrete mismatch can be reused.
        if cacheable && (complete || !possible) {
            self.definite_impl_projection_checks
                .insert((imp, args), possible);
        }
        possible
    }

    /// Whether `ty` may implement `t`: through a bound in scope, or an
    /// `impl` block of `t` that may be for it and whose bounds may hold.
    pub(super) fn may_implement(&mut self, ty: Ty, t: TraitId) -> bool {
        self.probe(|cx| cx.may_hold(ty, t, None, 0))
    }

    /// Whether an `impl` block of `t` may be for `ty`, its bounds aside:
    /// a method found through it "exists" for rustc's messages.
    fn has_impl_header(&mut self, ty: Ty, t: TraitId) -> bool {
        self.probe(|cx| cx.may_hold(ty, t, None, u32::MAX - 1))
    }

    /// Whether a trait item called `name` exists for `ty` through an
    /// `impl` block whose bounds do not hold: rustc's "the method `m`
    /// exists for struct `W<S>`, but its trait bounds were not
    /// satisfied".
    pub(super) fn exists_unmet(&mut self, ty: Ty, name: Symbol, methods: bool) -> bool {
        let items = self.items;
        if !items.trait_fns.contains_key(&name) {
            return false;
        }
        let in_scope = self.traits_in_scope_with(name);
        in_scope.into_iter().any(|t| {
            let has = match items.traits[t].value(items, name) {
                Some(AssocItem::Function(f)) => !methods || items.functions[f].has_self,
                Some(AssocItem::Const(_)) => !methods,
                None => false,
            };
            has && self.has_impl_header(ty, t)
        })
    }

    /// Whether a method called `name` that takes `self` by value exists
    /// for a reference to `ty` through an `impl` block whose bounds do
    /// not hold, as rustc's probe finds `<&A as Ord>::max`, which needs
    /// `A: Ord`, for `a.max(b)` once it borrows `a`.
    pub(super) fn exists_unmet_for_ref(&mut self, ty: Ty, name: Symbol) -> bool {
        let items = self.items;
        if !items.trait_fns.contains_key(&name) {
            return false;
        }
        let in_scope = self.traits_in_scope_with(name);
        in_scope.into_iter().any(|t| {
            let by_value = match items.traits[t].value(items, name) {
                Some(AssocItem::Function(f)) => {
                    items.functions[f].has_self && super::self_mode(self.sigs, f).is_none()
                }
                _ => false,
            };
            by_value
                && [Mutability::Not, Mutability::Mut]
                    .into_iter()
                    .any(|m| self.has_impl_header(Ty::new(TyKind::Ref(m, ty)), t))
        })
    }

    /// Whether `ty: t` (with `args`, if given) may hold, unifying as it
    /// goes; call it in a probe.
    pub(super) fn may_hold(&mut self, ty: Ty, t: TraitId, args: Option<&[Ty]>, depth: u32) -> bool {
        self.may_hold_cached(
            ty,
            t,
            args,
            depth,
            &mut FxHashSet::default(),
            &mut Vec::new(),
            &mut false,
        )
    }

    /// A closed goal can still depend on unification with an open bound.
    /// Do not share answers while those environment variables can change or
    /// be rolled back by a probe.
    fn stable_solver_env(&self) -> bool {
        self.param_env
            .iter()
            .all(|p| !p.self_ty.has_infer() && !p.trait_ref.args.iter().any(|a| a.has_infer()))
            && self.env_projections.iter().all(|p| {
                !p.ty.has_infer()
                    && !p
                        .alias
                        .args
                        .iter()
                        .chain(p.alias.family_args)
                        .any(|a| a.has_infer())
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn may_hold_cached(
        &mut self,
        ty: Ty,
        t: TraitId,
        args: Option<&[Ty]>,
        depth: u32,
        proven: &mut FxHashSet<ProbeGoal>,
        auto_active: &mut Vec<(Ty, TraitId)>,
        hit_auto_cycle: &mut bool,
    ) -> bool {
        // Inspect only roots before eligibility: `known` recursively walks
        // shared unresolved DAGs even though their flags already rule them out.
        let known = self.shallow(ty);
        let args = args.map(|args| crate::ty::map_list(args, |a| self.shallow(a)));
        let stable = rigid_goal_type(known)
            && args.is_none_or(|args| args.iter().all(|&a| rigid_goal_type(a)))
            && self.stable_solver_env();
        let key = (known, t, args, depth);
        if stable && proven.contains(&key) {
            return true;
        }
        let mut child_cycle = false;
        let holds =
            self.may_hold_uncached(ty, t, args, depth, proven, auto_active, &mut child_cycle);
        if child_cycle {
            *hit_auto_cycle = true;
        } else if holds && stable {
            // No failures, unresolved inputs, cycle assumptions, or answers
            // from another probe are reused. Include the budget so the depth
            // cutoff cannot prove a shallower goal.
            proven.insert(key);
        }
        holds
    }

    #[allow(clippy::too_many_arguments)]
    fn may_hold_uncached(
        &mut self,
        ty: Ty,
        t: TraitId,
        args: Option<&[Ty]>,
        depth: u32,
        proven: &mut FxHashSet<ProbeGoal>,
        auto_active: &mut Vec<(Ty, TraitId)>,
        hit_auto_cycle: &mut bool,
    ) -> bool {
        #[cfg(test)]
        tests::step();
        let ty = self.coroutine_auto_trait_type(ty, t);
        if self.unresolved_coroutine_capture(ty, t) {
            return true;
        }
        if ty == Ty::ERROR
            || matches!(ty.kind(), TyKind::Infer(v) if !self.unknown(v).0 && !self.float_var(v))
        {
            return true;
        }
        if flux_solve::traits::is_auto_trait(self.items, t) && matches!(ty.kind(), TyKind::Infer(_))
        {
            return true;
        }
        if flux_solve::traits::requires_coroutine_witness(
            self.items,
            self.sigs,
            Predicate {
                self_ty: ty,
                trait_ref: TraitRef {
                    trait_: t,
                    name: self.items.traits[t].name,
                    args: Ty::list(args.unwrap_or(&[])),
                },
            },
        ) {
            // A candidate can wait for MIR; committing its bound records a goal.
            return true;
        }
        // Not if deep enough or, from `has_impl_header`, bounds aside.
        let check_bounds = depth < 64;
        if self.items.traits[t].lang == Some(flux_intern::sym::sized) {
            return !self.is_unsized(ty);
        }
        if flux_solve::traits::is_builtin_trait(self.items, t, ty) {
            return true;
        }
        if let Some(found) = flux_solve::traits::fn_goal(self.items, t, ty) {
            return match found {
                flux_solve::traits::ClosureGoal::Fn(_, params) => args
                    .and_then(|a| a.first())
                    .is_none_or(|&a| self.unify_callable_types(a, params)),
                _ => false,
            };
        }
        if let TyKind::Closure(_, closure_args) = ty.kind() {
            match flux_solve::traits::closure_goal(self.items, t, closure_args) {
                flux_solve::traits::ClosureGoal::Fn(kind, params) => {
                    let parts = crate::ClosureArgs::split(closure_args);
                    let kind_ok = crate::ClosureKind::from_ty(self.shallow(parts.kind))
                        .is_none_or(|k| k <= kind);
                    return kind_ok
                        && args
                            .and_then(|a| a.first())
                            .is_none_or(|&a| self.unify_callable_types(a, params));
                }
                flux_solve::traits::ClosureGoal::Upvars(_) => return true,
                // Through blanket `impl` blocks, below.
                flux_solve::traits::ClosureGoal::No => {}
            }
        }
        let alias_bounds = self.alias_bounds(ty);
        let candidates: Vec<Predicate> = self
            .param_env
            .iter()
            .chain(&alias_bounds)
            .filter(|p| p.trait_ref.trait_ == t)
            .copied()
            .collect();
        // A bound whose receiver and arguments unify with those wanted
        // (`Vec<T>: Tr` for `Vec<?0>`, or `C: Index<usize>` for `c[0]`).
        let in_env = candidates.iter().any(|p| {
            self.probe(|cx| match args {
                Some(a) => {
                    a.len() == p.trait_ref.args.len()
                        && cx.unify_caller_predicate(
                            *p,
                            Predicate {
                                self_ty: ty,
                                trait_ref: TraitRef {
                                    args: Ty::list(a),
                                    ..p.trait_ref
                                },
                            },
                        )
                }
                None => {
                    let known = cx.known(ty);
                    let receiver = cx.caller_receiver(p.self_ty, known);
                    cx.unify(receiver, ty)
                }
            })
        });
        if in_env {
            return true;
        }
        let (items, sigs) = (self.items, self.sigs);
        let goal = Predicate {
            self_ty: ty,
            trait_ref: TraitRef {
                trait_: t,
                name: items.traits[t].name,
                args: Ty::list(args.unwrap_or(&[])),
            },
        };
        if let Some(nested) = flux_solve::traits::auto_trait_requirements(items, sigs, goal) {
            if !check_bounds {
                return true;
            }
            let auto_key = (self.known(ty), t);
            if auto_active.contains(&auto_key) {
                *hit_auto_cycle = true;
                return true;
            }
            auto_active.push(auto_key);
            let holds = nested.into_iter().all(|p| {
                let p = self.normalize_predicate(p, TextRange::default());
                self.may_hold_cached(
                    p.self_ty,
                    p.trait_ref.trait_,
                    Some(p.trait_ref.args),
                    depth + 1,
                    proven,
                    auto_active,
                    hit_auto_cycle,
                )
            });
            auto_active.pop();
            return holds;
        }
        self.candidate_impls(t, ty).any(|imp| {
            self.probe(|cx| {
                let Some(vars) = cx.unify_impl_header(imp, ty, args) else {
                    return false;
                };
                if !check_bounds {
                    return true;
                }
                cx.infer_impl_projection_outputs(imp, &vars);
                let nested = cx.sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
                nested
                    .iter()
                    .all(|p| cx.seed_callable_impl_inputs(p.subst(&vars)))
                    && nested.iter().all(|p| {
                        let p = cx.normalize_predicate(p.subst(&vars), TextRange::default());
                        let args: Vec<Ty> = p.trait_ref.args.to_vec();
                        cx.may_hold_cached(
                            p.self_ty,
                            p.trait_ref.trait_,
                            Some(&args),
                            depth + 1,
                            proven,
                            auto_active,
                            hit_auto_cycle,
                        )
                    })
                    && cx.impl_projection_bounds_possible(imp, &vars)
            })
        })
    }

    /// The traits whose methods may be called here: those named in the
    /// module's scope, and the prelude's.
    pub(super) fn traits_in_scope(&self) -> &[TraitId] {
        self.sigs.traits_in_scope.get(self.module)
    }

    /// The traits in scope with a function or constant called `name`,
    /// by index: those of the traits in scope or those with the name,
    /// whichever are fewer, that are also the others.
    fn traits_in_scope_with(&self, name: Symbol) -> Vec<TraitId> {
        let items = self.items;
        let in_scope = self.traits_in_scope();
        let with = items.trait_fns.get(&name).map_or(&[][..], |v| v);
        let mut found = if with.len() < in_scope.len() {
            let mut found: Vec<TraitId> = with
                .iter()
                .copied()
                .filter(|t| {
                    in_scope
                        .binary_search_by_key(&t.index(), |u| u.index())
                        .is_ok()
                })
                .collect();
            found.sort_unstable_by_key(|t| t.index());
            found.dedup();
            found
        } else {
            in_scope
                .iter()
                .copied()
                .filter(|&t| items.traits[t].value(items, name).is_some())
                .collect()
        };
        // A trait named by the enclosing impl is in scope throughout
        // its methods, even when its path was qualified in the header.
        if let Some(t) = self.self_trait.map(|t| t.trait_)
            && items.traits[t].value(items, name).is_some()
            && let Err(index) = found.binary_search_by_key(&t.index(), |u| u.index())
        {
            found.insert(index, t);
        }
        found
    }

    /// The methods called `name` of the traits in scope that `ty` may
    /// implement; with the trait's generic arguments when a bound gives
    /// them. `methods` for those with `self` only.
    pub(super) fn trait_items(
        &mut self,
        ty: Ty,
        name: Symbol,
        methods: bool,
    ) -> Vec<(FunctionId, Option<TraitRef>)> {
        self.trait_values(ty, name, methods)
            .into_iter()
            .filter_map(|(item, t)| match item {
                AssocItem::Function(f) => Some((f, t)),
                AssocItem::Const(_) => None,
            })
            .collect()
    }

    /// The functions and constants called `name` of the traits in scope
    /// that `ty` may implement, as [`Self::trait_items`]; functions only
    /// if `methods`, and those with `self`.
    fn trait_values(
        &mut self,
        ty: Ty,
        name: Symbol,
        methods: bool,
    ) -> Vec<(AssocItem, Option<TraitRef>)> {
        let ty = self.shallow(ty);
        let items = self.items;
        if !items.trait_fns.contains_key(&name) {
            return Vec::new();
        }
        let wanted = |t: TraitId| match items.traits[t].value(items, name)? {
            AssocItem::Function(f) if !methods || items.functions[f].has_self => {
                Some(AssocItem::Function(f))
            }
            AssocItem::Const(c) if !methods => Some(AssocItem::Const(c)),
            _ => None,
        };
        let in_scope = self.traits_in_scope_with(name);
        let object_traits = match ty.kind() {
            TyKind::Dynamic(object) => flux_solve::objects::supertraits_of(items, object.trait_),
            _ => Vec::new(),
        };
        let mut found: Vec<(AssocItem, Option<TraitRef>)> = Vec::new();
        if ty.has_params() || matches!(ty.kind(), TyKind::Opaque(_) | TyKind::Dynamic(_)) {
            let mut alias_bounds = self.alias_bounds(ty);
            let known = self.known(ty);
            let matches_receiver = |p: &Predicate| p.self_ty == ty || p.self_ty == known;
            let caller_bounds = self.param_env.iter().copied().filter(matches_receiver);
            if matches!(known.kind(), TyKind::Alias(_)) {
                // A caller's bound on a projection takes precedence over
                // the declaration's bound for the same trait.
                alias_bounds.retain(|declared| {
                    !caller_bounds
                        .clone()
                        .any(|caller| caller.trait_ref.trait_ == declared.trait_ref.trait_)
                });
            }
            for p in caller_bounds.chain(alias_bounds.into_iter().filter(matches_receiver)) {
                if let Some(f) = wanted(p.trait_ref.trait_) {
                    // Bounds expose methods without an import on a type
                    // parameter or an object's principal/supertraits. Bounds
                    // on projections, opaque types and generic aggregates
                    // still require the providing trait to be in scope.
                    if !matches!(ty.kind(), TyKind::Param(_))
                        && !object_traits.contains(&p.trait_ref.trait_)
                        && !in_scope.contains(&p.trait_ref.trait_)
                    {
                        continue;
                    }
                    if let Some((_, chosen)) = found.iter_mut().find(|(g, _)| *g == f) {
                        // One method may have several caller-provided trait
                        // argument lists. Keep its identity, but let ordinary
                        // call constraints choose the actual bound afterward.
                        if chosen.is_some_and(|old| old != p.trait_ref) {
                            *chosen = None;
                        }
                    } else {
                        found.push((f, Some(p.trait_ref)));
                    }
                }
            }
        }
        // Associated paths on a declared type parameter use its caller
        // bounds before inferred impl candidates. Receiver methods apply this
        // priority later, after comparing their actual autoref modes.
        if !methods && matches!(ty.kind(), TyKind::Param(_)) && !found.is_empty() {
            return found;
        }
        // Static associated lookup can choose an unambiguous trait before
        // Self is known. Its obligation remains pending while arguments or
        // the expected result supply Self; receiver method lookup cannot.
        if methods
            && let TyKind::Infer(var) = ty.kind()
            && !self.unknown(var).0
            && !self.float_var(var)
        {
            return found;
        }
        for t in in_scope {
            let Some(f) = wanted(t) else {
                continue;
            };
            if found.iter().any(|(g, _)| *g == f) {
                continue;
            }
            // An omitted argument in `Inner::default()` can come from
            // the expected return type. Keep a trait with a compatible
            // caller bound even when no concrete impl exists to find yet.
            if self.may_implement(ty, t)
                || (!methods
                    && ty.has_infer()
                    && (0..self.param_env.len()).any(|index| {
                        let bound = self.param_env[index];
                        bound.trait_ref.trait_ == t
                            && self.can_unify(self.caller_receiver(bound.self_ty, ty), ty)
                    }))
            {
                found.push((f, None));
            }
        }
        found
    }

    /// The function or constant an associated path `callee` names: `T::f`,
    /// `S::f`, `<T as Tr>::f`, `<T>::f` or `Tr::f`, with the type it is
    /// on (`Self`, for a trait's) and the trait's generic arguments, if
    /// known. `None` if there is none (reported).
    pub(super) fn resolve_assoc(
        &mut self,
        callee: ExprId,
        self_ty: Option<Ty>,
        trait_: Option<TraitId>,
        name: Symbol,
    ) -> Option<(AssocItem, Option<Ty>, Option<Vec<Ty>>)> {
        let segment = self.source_map.segments.get(callee).copied();
        let segment = segment.unwrap_or_else(|| self.range(callee));
        if self_ty == Some(Ty::ERROR) {
            return None;
        }
        if let Some(t) = trait_ {
            let items = self.items;
            let item = items.traits[t].value(items, name)?;
            let written = self
                .body
                .generic_args
                .get(callee)
                .and_then(|g| g.ty.clone());
            let params = &items.traits[t].generics.params;
            let defaults = self
                .sigs
                .trait_defaults
                .get(t)
                .map_or(&[][..], |d| d.as_ref());
            let mut args = match written {
                Some(written) => {
                    let args: Vec<Ty> = written
                        .types
                        .iter()
                        .enumerate()
                        .map(|(i, &ty)| match params.get(i) {
                            Some(param) => {
                                self.resolve_generic_arg_ref(ty, param, items.traits[t].loc.module)
                            }
                            None => self.resolve_type_ref(ty),
                        })
                        .collect();
                    if args.len() > params.len()
                        || params[args.len()..].iter().any(|p| p.default.is_none())
                    {
                        if !args.contains(&Ty::ERROR) {
                            let message = crate::wrong_arg_count("trait", params.len(), args.len());
                            self.error(written.segment, message);
                        }
                        return None;
                    }
                    args
                }
                None if self_ty.is_some()
                    && defaults.len() == params.len()
                    && defaults.iter().all(Option::is_some) =>
                {
                    Vec::new()
                }
                None => return Some((item, self_ty, None)),
            };
            let mut target = self_ty;
            if args.len() < params.len() {
                let receiver = *target.get_or_insert_with(|| self.new_var(false, segment));
                let mut substitutions = Vec::with_capacity(1 + params.len());
                substitutions.push(receiver);
                substitutions.extend_from_slice(&args);
                for index in args.len()..params.len() {
                    let default = defaults.get(index).copied().flatten()?;
                    let default = default.subst(&substitutions);
                    args.push(default);
                    substitutions.push(default);
                }
            }
            return Some((item, target, Some(args)));
        }
        let self_ty = self.shallow(self_ty?);
        let mut private_candidates = Vec::new();
        let mut private_const = false;
        // `<S>::f`: the type's own items come before its traits'.
        if let Some(target) = crate::impl_target(self.items, self_ty) {
            let candidates: Vec<_> = self
                .items
                .assoc_functions(target, name)
                .into_iter()
                .filter(|&f| {
                    if self
                        .items
                        .is_visible(self.items.functions[f].loc.vis, self.module)
                    {
                        true
                    } else {
                        private_candidates.push(f);
                        false
                    }
                })
                .collect();
            if !candidates.is_empty() {
                let mut found = self.select(candidates.iter().copied(), Some(self_ty));
                if matches!(found, Err(2..)) && self.infer_projected_owner(self_ty) {
                    found = self.select(candidates.into_iter(), Some(self_ty));
                }
                match found {
                    Ok(function) => {
                        return Some((AssocItem::Function(function), Some(self_ty), None));
                    }
                    Err(0) => {}
                    Err(_) => {
                        self.error(segment, "multiple applicable items in scope");
                        return None;
                    }
                }
            }
            let constants: Vec<_> = self
                .items
                .assoc
                .get(&(target, name))
                .into_iter()
                .flatten()
                .filter_map(|item| match item {
                    AssocItem::Const(c) => Some(*c),
                    _ => None,
                })
                .collect();
            let mut selected_const = None;
            for c in constants {
                let applies = self.items.consts[c]
                    .owner
                    .and_then(flux_hir::Owner::as_impl)
                    .is_some_and(|owner| self.impl_applies(owner, self_ty));
                if !applies {
                    continue;
                }
                if self
                    .items
                    .is_visible(self.items.consts[c].loc.vis, self.module)
                {
                    if selected_const.replace(c).is_some() {
                        self.error(segment, "multiple applicable items in scope");
                        return None;
                    }
                } else {
                    private_const = true;
                }
            }
            if let Some(c) = selected_const {
                return Some((AssocItem::Const(c), Some(self_ty), None));
            }
        }
        let found = self.trait_values(self_ty, name, false);
        match found.as_slice() {
            [(item, trait_ref)] => Some((*item, Some(self_ty), trait_ref.map(|t| t.args.to_vec()))),
            [] => {
                if self
                    .select(private_candidates.into_iter(), Some(self_ty))
                    .is_ok()
                {
                    self.error(segment, format!("associated function `{name}` is private"));
                    return None;
                }
                if private_const {
                    self.error(segment, format!("associated constant `{name}` is private"));
                    return None;
                }
                let items = self.items;
                let in_some_trait = items.trait_fns.contains_key(&name);
                if self.exists_unmet(self_ty, name, false) {
                    let message = format!(
                        "the associated function or constant `{name}` exists for {}, but its trait bounds were not satisfied",
                        self.describe_kind(self_ty)
                    );
                    self.error(segment, message);
                    return None;
                }
                let message = match self_ty.kind() {
                    TyKind::Int(_) | TyKind::Bool if !in_some_trait => {
                        format!("`{}::{name}` is not supported yet", self.describe(self_ty))
                    }
                    _ => self.not_found(Some(self_ty), name),
                };
                self.error(segment, message);
                None
            }
            _ => {
                self.error(segment, "multiple applicable items in scope");
                None
            }
        }
    }

    /// A receiver such as `Matrix<D, Heap::Buffer<D, T>>` can name a
    /// constructor before its dimensions are explicit. A unique caller
    /// bound on the projection's owner fixes the input to that projection.
    fn infer_projected_owner(&mut self, receiver: Ty) -> bool {
        let TyKind::Adt(_, args) = receiver.kind() else {
            return false;
        };
        let mut changed = false;
        for &ty in args {
            let TyKind::Alias(alias) = ty.kind() else {
                continue;
            };
            let alias = alias.map_args(|arg| self.known(arg));
            if self.has_unknown(alias.args[0])
                || !alias.args[1..].iter().any(|&arg| self.has_unknown(arg))
            {
                continue;
            }
            let goal = flux_solve::traits::alias_predicate(alias);
            let mut candidates = Vec::new();
            for index in 0..self.param_env.len() {
                let bound = self.param_env[index];
                if bound.self_ty == goal.self_ty
                    && bound.trait_ref.trait_ == goal.trait_ref.trait_
                    && !candidates.contains(&bound)
                    && self.probe(|cx| cx.unify_caller_predicate(bound, goal))
                {
                    candidates.push(bound);
                }
            }
            if let [bound] = candidates.as_slice() {
                changed |= self.unify_caller_predicate(*bound, goal);
            }
        }
        changed
    }

    /// Registers the bounds a path to constant `konst` with generic
    /// arguments `args` needs: its trait's, for `Self`, or its block's;
    /// `target` is the type it was found on, if known.
    pub(super) fn register_const_bounds(
        &mut self,
        expr: ExprId,
        konst: flux_hir::ConstId,
        args: &[Ty],
        target: Option<Ty>,
    ) {
        let (items, sigs) = (self.items, self.sigs);
        let data = &items.consts[konst];
        let Some(name) = data.name else {
            return;
        };
        let segment = self.source_map.segments.get(expr).copied();
        let segment = segment.unwrap_or_else(|| self.range(expr));
        let known = target.filter(|&t| !self.has_unknown(t));
        let item_bounds = |ty| ObligationKind::ItemBounds {
            what: "associated function or constant",
            name,
            ty,
        };
        match data.owner {
            Some(Owner::Trait(t)) => {
                let pred = flux_solve::traits::trait_self_predicate(items, t).subst(args);
                let qself = match self.body.exprs[expr] {
                    flux_hir::Expr::Path(flux_hir::Res::Assoc {
                        ty: Some(ty),
                        trait_: Some(_),
                        ..
                    }) => self.source_map.types.get(ty).copied(),
                    _ => None,
                };
                let (range, kind) = match (qself, known) {
                    (Some(qself), _) => (qself, ObligationKind::Bound),
                    (None, Some(ty)) => (segment, item_bounds(ty)),
                    (None, None) => (
                        segment,
                        ObligationKind::TraitCall {
                            range: self.range(expr),
                            constant: true,
                        },
                    ),
                };
                self.register(pred, range, kind);
                if self.owner_fn.is_none() {
                    // Keep relevance local to this selected trait constant's
                    // membership obligation. Other bounds retain their checks.
                    self.obligations.last_mut().unwrap().const_output = Some(
                        sigs.consts
                            .get(konst)
                            .copied()
                            .unwrap_or(Ty::ERROR)
                            .subst(args),
                    );
                }
                for p in sigs.trait_predicates.get(t).into_iter().flatten() {
                    self.register(p.subst(args), segment, ObligationKind::Bound);
                }
            }
            Some(Owner::Impl(imp)) => {
                for p in sigs.impl_predicates.get(imp).into_iter().flatten() {
                    let kind = match known {
                        Some(ty) => item_bounds(ty),
                        None => ObligationKind::Bound,
                    };
                    self.register(p.subst(args), segment, kind);
                }
            }
            None => {}
        }
        self.select_obligations();
    }

    /// The type a path names before an associated item: as a type, except
    /// that a generic struct or alias without arguments (`W::f`) gets new
    /// variables for its parameters. Expanding the alias preserves fixed
    /// arguments such as a hasher chosen by `FxHashMap`.
    /// The lifetimes of the type before an associated item (`argument`)
    /// are left to the call's regions, or reported after inference.
    pub(super) fn resolve_path_type(
        &mut self,
        ty: flux_hir::TypeRefId,
        argument: bool,
        infer_missing: bool,
    ) -> Ty {
        let items = self.items;
        let omitted_types = |path: &flux_hir::Path| {
            path.args(path.segments.len().saturating_sub(1))
                .is_none_or(|args| {
                    args.types.is_empty()
                        && args.bindings.is_empty()
                        && args.bounds.is_empty()
                        && !args.parenthesized
                })
        };
        if infer_missing
            && let flux_hir::TypeRef::Path(path) = &self.body.types[ty]
            && path.qself.is_none()
            && omitted_types(path)
            && let Ok(flux_hir::def_map::Resolved::Def(flux_hir::def_map::Def::Struct(s))) =
                items.resolve(self.module, path, flux_hir::def_map::Ns::Types)
            && !items.structs[s].generics.is_empty()
        {
            let origin = self.source_map.types.get(ty).copied().unwrap_or_default();
            let count = items.structs[s].generics.len();
            let args: Vec<Ty> = (0..count).map(|_| self.new_var(false, origin)).collect();
            let resolved = Ty::adt(s, items.structs[s].name, &args);
            self.check_written_lifetimes(ty, resolved, false, argument);
            return resolved;
        }
        if infer_missing
            && let flux_hir::TypeRef::Path(path) = &self.body.types[ty]
            && path.qself.is_none()
            && omitted_types(path)
            && let Ok(flux_hir::def_map::Resolved::Def(flux_hir::def_map::Def::TypeAlias(alias))) =
                items.resolve(self.module, path, flux_hir::def_map::Ns::Types)
            && !items.type_aliases[alias].generics.is_empty()
        {
            let origin = self.source_map.types.get(ty).copied().unwrap_or_default();
            let count = items.type_aliases[alias].generics.len();
            let args: Vec<Ty> = (0..count).map(|_| self.new_var(false, origin)).collect();
            let template = crate::expand_alias(
                items,
                alias,
                Some(&self.lens),
                Some(&self.sigs.trait_defaults),
                &mut Vec::new(),
            );
            let resolved = template.subst(&args);
            self.check_written_lifetimes(ty, resolved, false, argument);
            return resolved;
        }
        // The written type is recorded as the selected trait method's Self
        // argument, or an inherent method's `impl` self type, after
        // inference, alongside written turbofish types; other uses report
        // its named lifetimes then.
        self.resolve_body_type_with(
            ty,
            false,
            argument
                && matches!(
                    self.body.types[ty],
                    flux_hir::TypeRef::Ref { .. } | flux_hir::TypeRef::Path(_)
                ),
            argument && infer_missing,
        )
    }

    pub(super) fn resolve_assoc_self(&mut self, expr: ExprId, ty: flux_hir::TypeRefId) -> Ty {
        // A receiver written between angle brackets follows type syntax.
        let qualified = self
            .body
            .generic_args
            .get(expr)
            .is_some_and(|g| g.qualified);
        self.resolve_path_type(ty, true, !qualified)
    }

    /// Whether a block for another instance of `ty`'s struct has a method
    /// `name`: rustc then names the struct with its parameters (`W<T>`)
    /// in "no method named" errors.
    pub(super) fn other_instance_has(&mut self, ty: Ty, name: Symbol) -> bool {
        let TyKind::Adt(adt, args) = ty.kind() else {
            return false;
        };
        let items = self.items;
        if args.is_empty() {
            return false;
        }
        let target = flux_hir::ImplTarget::Struct(adt.strukt);
        if items.assoc.contains_key(&(target, name)) {
            return true;
        }
        let traits = items.trait_fns.get(&name).map_or(&[][..], |v| v);
        let head = Some(crate::impl_index::Head::Adt(adt.strukt));
        traits.iter().any(|&t| {
            let mut impls = self.sigs.impl_index.impls_with_head(items, t, head);
            impls.any(|imp| {
                matches!(self.sigs.impls.get(imp).map(|t| t.kind()), Some(TyKind::Adt(a, _)) if a.strukt == adt.strukt)
            })
        })
    }

    /// Registers the bounds of a call of `function` with generic
    /// arguments `args`, at `site`; `target`, the type the item was found
    /// on if it was known then, makes its block's bounds rustc's "exists
    /// but its trait bounds were not satisfied". Whether there were any;
    /// obligations were then selected.
    pub(super) fn register_call_bounds(
        &mut self,
        function: FunctionId,
        args: &[Ty],
        site: CallSite<'_>,
        target: Option<Ty>,
    ) -> bool {
        let (items, sigs) = (self.items, self.sigs);
        let data = &items.functions[function];
        let own = sigs.fn_predicates.get(function).map_or(0, |p| p.len());
        let owner_bounds = match data.owner {
            Some(Owner::Impl(imp)) => sigs.impl_predicates.get(imp).is_some_and(|p| !p.is_empty()),
            Some(Owner::Trait(_)) => true,
            None => false,
        };
        let projections = sigs
            .fn_projections
            .get(function)
            .is_some_and(|p| !p.is_empty())
            || match data.owner {
                Some(Owner::Impl(imp)) => sigs.impl_projections.get(imp).is_some(),
                Some(Owner::Trait(t)) => sigs.trait_projections.get(t).is_some(),
                None => false,
            };
        if own == 0 && !owner_bounds && !projections {
            return false;
        }
        let preds = predicates_of(items, sigs, function);
        let owner_count = match data.owner {
            Some(Owner::Impl(imp)) => sigs.impl_predicates.get(imp).map_or(0, |p| p.len()),
            Some(Owner::Trait(t)) => 1 + sigs.trait_predicates.get(t).map_or(0, |p| p.len()),
            None => 0,
        };
        let what = if site.receiver.is_some() {
            "method"
        } else {
            "associated function or constant"
        };
        for (k, p) in preds.iter().enumerate() {
            let pred = p.subst(args);
            let known = target.filter(|&t| !self.has_unknown(t));
            let (range, kind) = match (data.owner, known) {
                (Some(Owner::Trait(_)), _) if k == 0 => match (site.qself, known) {
                    (Some(qself), _) => (qself, ObligationKind::Bound),
                    // The trait's arguments are the arguments' to come
                    // (`str: PartialEq<?R>` of `a.eq(&b)`): unmet, it is
                    // rustc's E0277 at the argument that gave them.
                    (None, Some(_))
                        if let Some(arg) = self.trait_args_argument(function, &pred, site) =>
                    {
                        (self.range(arg), ObligationKind::Bound)
                    }
                    (None, Some(ty)) => (
                        site.callee,
                        ObligationKind::ItemBounds {
                            what,
                            name: data.name,
                            ty,
                        },
                    ),
                    (None, None) if site.receiver.is_some() => (site.callee, ObligationKind::Bound),
                    (None, None) => (
                        self.bound_range(function, *p, site),
                        ObligationKind::TraitCall {
                            range: site.whole,
                            constant: false,
                        },
                    ),
                },
                (Some(Owner::Impl(_)), Some(ty)) if k < owner_count => (
                    site.callee,
                    ObligationKind::ItemBounds {
                        what,
                        name: data.name,
                        ty,
                    },
                ),
                _ => (self.bound_range(function, *p, site), ObligationKind::Bound),
            };
            self.register(pred, range, kind);
        }
        // `T: Tr<Out = u8>`: what the arguments' associated types must be.
        let projections = flux_solve::traits::declared_projections(items, sigs, function);
        for p in projections {
            // On a method's `Self` (`Self: Iterator<Item = &'a T>`), at
            // the receiver, as rustc reports it.
            let on_self = first_param(p.alias.args[0]) == Some(0)
                && matches!(items.functions[function].owner, Some(Owner::Trait(_)));
            if on_self && let Some(receiver) = site.receiver {
                let range = self.range(receiver);
                self.register_projection(p.subst(args), range);
                continue;
            }
            let range = self.bound_range(
                function,
                Predicate {
                    self_ty: p.alias.args[0],
                    trait_ref: TraitRef {
                        trait_: p.alias.trait_,
                        name: p.alias.trait_name,
                        args: Ty::list(&p.alias.args[1..]),
                    },
                },
                site,
            );
            self.register_projection(p.subst(args), range);
        }
        self.select_obligations();
        true
    }

    /// Whether `ty` has variables nothing gave a type yet.
    pub(super) fn has_unknown(&mut self, ty: Ty) -> bool {
        let mut unknown = Vec::new();
        self.unknown_vars(ty, &mut unknown);
        self.numeric_vars(ty, &mut unknown);
        !unknown.is_empty()
    }

    /// The one argument of method call `site` whose parameter's type
    /// mentions the trait's generic parameters, if the trait's
    /// arguments in `pred`, its `Self` bound, are still unknown.
    fn trait_args_argument(
        &mut self,
        function: FunctionId,
        pred: &Predicate,
        site: CallSite<'_>,
    ) -> Option<ExprId> {
        if site.receiver.is_none() || !pred.trait_ref.args.iter().any(|&t| self.has_unknown(t)) {
            return None;
        }
        let count = pred.trait_ref.args.len() as u32;
        let params = &self.sigs[function].params;
        let mut mentioning = params
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, ty)| (1..=count).any(|i| mentions(**ty, i)));
        let (i, _) = mentioning.next()?;
        if mentioning.next().is_some() {
            return None;
        }
        site.args.get(i - 1).copied()
    }

    /// Where rustc reports bound `p` of a call of `function` unmet: at
    /// the generic argument written for the parameter it bounds, else at
    /// the one argument whose type mentions it, else at the callee if
    /// several do, else at the whole call.
    fn bound_range(&self, function: FunctionId, p: Predicate, site: CallSite<'_>) -> TextRange {
        let (items, sigs) = (self.items, self.sigs);
        let data = &items.functions[function];
        let Some(param) = first_param(p.self_ty) else {
            return site.callee;
        };
        let first_own = owner_param_count(items, data.owner) as u32;
        if param < first_own {
            // A bound on the block's or trait's parameter in the
            // method's `where`.
            let own = sigs.fn_predicates.get(function).map_or(&[][..], |p| p);
            if own.contains(&p) {
                return site.callee;
            }
        }
        if param >= first_own
            && let Some(written) = self
                .body
                .generic_args
                .get(site.expr)
                .and_then(|g| g.item.as_ref())
            && let Some(&ty) = written.types.get((param - first_own) as usize)
            && let Some(&range) = self.source_map.types.get(ty)
        {
            return range;
        }
        let sig = &sigs[function];
        let mentions: Vec<usize> = sig
            .params
            .iter()
            .enumerate()
            .filter(|(_, ty)| mentions(**ty, param))
            .map(|(i, _)| i)
            .collect();
        match mentions.as_slice() {
            // A method call's is at the method's name, as rustc has it.
            [] if site.receiver.is_some() => site.callee,
            [] => site.whole,
            &[i] => {
                let expr = match site.receiver {
                    Some(receiver) if i == 0 => Some(receiver),
                    Some(_) => site.args.get(i - 1).copied(),
                    None => site.args.get(i).copied(),
                };
                expr.map_or(site.callee, |e| self.range(e))
            }
            _ => site.callee,
        }
    }
}

/// The first generic parameter `ty` mentions.
pub(super) fn first_param(ty: Ty) -> Option<u32> {
    match ty.kind() {
        TyKind::Param(p) => Some(p.index),
        TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
            first_param(t)
        }
        TyKind::Tuple(list) | TyKind::Adt(_, list) | TyKind::Closure(_, list) => {
            list.iter().find_map(|&t| first_param(t))
        }
        TyKind::FnDef(_) | TyKind::FnPtr(_) => ty.children().find_map(first_param),
        _ => None,
    }
}

fn mentions(ty: Ty, index: u32) -> bool {
    crate::constrains_param(ty, index)
}

/// Closed inputs cannot be changed by unification in a later branch, nor
/// depend on the environment.
fn stable_goal_type(ty: Ty) -> bool {
    !ty.has_params() && rigid_goal_type(ty)
}

/// With generic parameters too, whose bounds stay the same in a body if the
/// environment has no variables ([`Ctx::stable_solver_env`]). Projections
/// deliberately do not participate in sharing.
fn rigid_goal_type(ty: Ty) -> bool {
    !ty.has_infer() && !ty.has_aliases() && !ty.has_opaques() && !ty.has_error()
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    thread_local! {
        static WORK: Cell<Option<usize>> = const { Cell::new(None) };
        static RESOLUTION_WORK: Cell<Option<usize>> = const { Cell::new(None) };
        static IMPL_MATCH_WORK: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub(super) fn impl_match_step() {
        IMPL_MATCH_WORK.with(|work| {
            if let Some(count) = work.get() {
                work.set(Some(count + 1));
            }
        });
    }

    #[test]
    fn nested_iterator_equalities_share_selected_impl_requirements() {
        let mut expression = "std::iter::empty()".to_owned();
        for _ in 0..14 {
            expression.push_str(".chain(element())");
        }
        let source = format!(
            "fn element() -> impl Iterator<Item = u32> {{ std::iter::once(7) }}
             fn iter() -> impl Iterator<Item = u32> {{ {expression} }}"
        );
        let (_, _, hir) = flux_hir::lower_text("chain.rs", &source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (function, (body, source_map)) = hir
            .bodies
            .iter()
            .find(|(id, _)| hir.items.functions[*id].name.as_str() == "iter")
            .unwrap();
        IMPL_MATCH_WORK.with(|work| work.set(Some(0)));
        let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
        let count = IMPL_MATCH_WORK.with(|work| work.replace(None).unwrap());
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert!(
            count < 4_000,
            "nested iterator equalities searched {count} impl headers"
        );
    }

    #[test]
    fn pending_const_arguments_do_not_search_impl_headers() {
        let mut source = String::from("trait Field<const N:usize>{type Value;}struct S;");
        for index in 0..64 {
            source.push_str(&format!("impl Field<{index}>for S{{type Value=u8;}}"));
        }
        source.push_str("const fn index()->usize{31}fn get<const N:usize>(_:S)-><S as Field<N>>::Value where S:Field<N>{loop{}}fn main(){let _:u8=get::<{index()}>(S);}");
        let (_, _, hir) = flux_hir::lower_text("pending_const.rs", &source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (function, (body, source_map)) = hir
            .bodies
            .iter()
            .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
            .unwrap();
        IMPL_MATCH_WORK.with(|work| work.set(Some(0)));
        let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
        let count = IMPL_MATCH_WORK.with(|work| work.replace(None).unwrap());
        assert!(
            !result.missing_lens.is_empty(),
            "the body must request its const argument"
        );
        assert!(
            count <= 8,
            "pending const inputs searched {count} impl headers"
        );
    }

    pub(super) fn step() {
        WORK.with(|work| {
            if let Some(count) = work.get() {
                assert!(
                    count < 8_000,
                    "diamond solver exceeded 8000 goal evaluations"
                );
                work.set(Some(count + 1));
            }
        });
    }

    pub(in crate::infer) fn resolution_step() {
        RESOLUTION_WORK.with(|work| {
            if let Some(count) = work.get() {
                assert!(
                    count < 128,
                    "solver cache preparation recursively resolved its inputs"
                );
                work.set(Some(count + 1));
            }
        });
    }

    #[test]
    fn solver_unresolved_dag_sized_work_bound() {
        use super::{Ctx, ObligationKind};
        use crate::traits::TraitRef;
        use crate::ty::Ty;
        use flux_syntax::TextRange;

        let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() {}");
        let (sigs, diagnostics) = crate::signatures(&hir.items);
        assert!(diagnostics.is_empty());
        let (function, (body, source_map)) = hir.bodies.iter().next().unwrap();
        let owner = super::super::Owner {
            function: Some(function),
            closure_owner: crate::ClosureOwner::Function(function),
            module: hir.items.functions[function].loc.module,
            self_ty: None,
            generics: Vec::new(),
            consts: Vec::new(),
            is_unsafe: false,
            const_context: None,
            ret: Ty::UNIT,
            param_env: Vec::new(),
            unsized_params: Vec::new(),
            env_projections: Vec::new(),
            caller_projections: Vec::new(),
            self_trait: None,
        };
        let mut cx = Ctx::new(&hir.items, &sigs, owner, body, source_map);
        let range = TextRange::default();
        let leaf = cx.new_var(false, range);
        let mut dag = leaf;
        for _ in 0..40 {
            dag = Ty::tuple(&[dag, dag]);
        }
        let sized = hir.items.lang_traits[&flux_intern::sym::sized];
        RESOLUTION_WORK.with(|work| work.set(Some(0)));
        assert!(cx.may_hold(dag, sized, Some(&[]), 0));
        cx.register(
            TraitRef {
                trait_: sized,
                name: flux_intern::sym::sized,
                args: Ty::list(&[]),
            }
            .with_self(dag),
            range,
            ObligationKind::Bound,
        );
        cx.select_obligations();
        let work = RESOLUTION_WORK.with(|work| work.replace(None).unwrap());
        assert_eq!(
            work, 0,
            "Sized cache preparation must not deep-resolve the DAG"
        );
        // While the structural tail is an unresolved inference variable,
        // `Sized` must wait rather than discharging prematurely.
        assert!(cx.has_pending_obligations());
        assert!(cx.diagnostics.is_empty());
        assert!(cx.unify(leaf, Ty::int(crate::IntTy::I32)));
        RESOLUTION_WORK.with(|work| work.set(Some(0)));
        cx.select_obligations();
        let work = RESOLUTION_WORK.with(|work| work.replace(None).unwrap());
        assert_eq!(
            work, 0,
            "Sized resolution after binding the tail must not deep-resolve the DAG"
        );
        assert!(!cx.has_pending_obligations());
        assert!(cx.diagnostics.is_empty());
    }

    #[test]
    fn solver_diamond_work_bound() {
        let text = include_str!("../../tests/data/ok/solver_diamond.rs");
        let (_, _, hir) = flux_hir::lower_text("main.rs", text);
        assert!(hir.diagnostics.is_empty());
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (function, (body, source_map)) = hir
            .bodies
            .iter()
            .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
            .expect("the diamond fixture has a main body");
        // Measure the diamond, not every embedded library body reached by
        // check_file. Library growth must not change this algorithmic bound.
        WORK.with(|work| work.set(Some(0)));
        let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
        let count = WORK.with(|work| work.replace(None).unwrap());
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        println!("diamond: {count} goal evaluations");
    }

    #[test]
    fn auto_trait_goals_of_a_body_share_their_proofs() {
        const LEVELS: usize = 40;
        const GOALS: usize = 100;
        let mut source = String::from("struct S0(u8); fn send<T: Send>() {}");
        for level in 1..=LEVELS {
            let field = level - 1;
            source.push_str(&format!("struct S{level}(S{field}, Vec<S{field}>);"));
        }
        let goals = format!("send::<S{LEVELS}>();").repeat(GOALS);
        source.push_str(&format!("fn main() {{ {goals} }}"));
        let (_, _, hir) = flux_hir::lower_text("main.rs", &source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (function, (body, source_map)) = hir
            .bodies
            .iter()
            .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
            .unwrap();
        IMPL_MATCH_WORK.with(|work| work.set(Some(0)));
        let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
        let count = IMPL_MATCH_WORK.with(|work| work.replace(None).unwrap());
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert!(
            count < LEVELS * 2,
            "{GOALS} equal goals over {LEVELS} types searched {count} impl headers"
        );
    }

    #[test]
    fn ambiguous_obligations_wait_for_their_variables() {
        for arguments in [("", "1"), ("let x = 1;", "x")] {
            let (before, argument) = arguments;
            let calls = format!("f({argument});").repeat(500);
            let source = format!("fn f<T: Into<i64>>(_: T) {{}} fn main() {{ {before} {calls} }}");
            let (_, _, hir) = flux_hir::lower_text("literals.rs", &source);
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let (sigs, errors) = crate::signatures(&hir.items);
            assert!(errors.is_empty(), "{errors:?}");
            let (function, (body, source_map)) = hir
                .bodies
                .iter()
                .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
                .unwrap();
            WORK.with(|work| work.set(Some(0)));
            let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
            let count = WORK.with(|work| work.replace(None).unwrap());
            assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
            // Registered, defaulted, and the selected impl's own bounds.
            assert!(count <= 6 * 500, "500 calls took {count} goal evaluations");
        }
    }

    #[test]
    fn closed_auto_trait_diamond_shares_expansions() {
        use std::fmt::Write;

        for (leaf, accepts) in [("()", true), ("*const u8", false)] {
            let mut source = format!("struct Node0({leaf});");
            for index in 1..=15 {
                let previous = index - 1;
                write!(
                    source,
                    "struct Left{index}(Node{previous});
                     struct Right{index}(Node{previous});
                     struct Node{index}(Left{index}, Right{index});"
                )
                .unwrap();
            }
            source
                .push_str("fn require_send<T: Send>() {} fn main() { require_send::<Node15>(); }");
            let (_, _, hir) = flux_hir::lower_text("auto_diamond.rs", &source);
            assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
            let (sigs, errors) = crate::signatures(&hir.items);
            assert!(errors.is_empty(), "{errors:?}");
            let (function, (body, source_map)) = hir
                .bodies
                .iter()
                .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
                .unwrap();
            WORK.with(|work| work.set(Some(0)));
            let result = crate::infer_body(&hir.items, &sigs, function, body, source_map);
            let count = WORK.with(|work| work.replace(None).unwrap());
            assert_eq!(
                result.diagnostics.is_empty(),
                accepts,
                "{:?}",
                result.diagnostics
            );
            assert!(
                count <= 128,
                "closed auto-trait diamond took {count} goal evaluations"
            );
        }
    }
    #[test]
    fn failed_predicate_probe_rolls_back_deferred_projection() {
        use super::Ctx;
        use crate::{IntTy, Predicate, TraitRef, Ty};
        use flux_intern::Symbol;
        use flux_syntax::TextRange;
        let source =
            "trait Family{type Out;}impl Family for i32{type Out=u16;}trait Pair<A,B>{}fn main(){}";
        let (_, _, hir) = flux_hir::lower_text("predicate_probe.rs", source);
        assert!(hir.diagnostics.is_empty());
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let (function, (body, source_map)) = hir
            .bodies
            .iter()
            .find(|(id, _)| hir.items.functions[*id].name.as_str() == "main")
            .unwrap();
        let owner = super::super::Owner {
            function: Some(function),
            closure_owner: crate::ClosureOwner::Function(function),
            module: hir.items.functions[function].loc.module,
            self_ty: None,
            generics: Vec::new(),
            consts: Vec::new(),
            is_unsafe: false,
            const_context: None,
            ret: Ty::UNIT,
            param_env: Vec::new(),
            unsized_params: Vec::new(),
            env_projections: Vec::new(),
            caller_projections: Vec::new(),
            self_trait: None,
        };
        let mut cx = Ctx::new(&hir.items, &sigs, owner, body, source_map);
        let trait_ref = |name: &str| {
            let (id, data) = hir
                .items
                .traits
                .iter()
                .find(|(_, t)| t.name.as_str() == name)
                .unwrap();
            TraitRef {
                trait_: id,
                name: data.name,
                args: &[],
            }
        };
        let input = cx.new_var(false, TextRange::default());
        let alias = flux_solve::traits::alias_of(
            &hir.items,
            trait_ref("Family"),
            input,
            Symbol::intern("Out"),
        );
        let actual = Predicate {
            self_ty: Ty::UNIT,
            trait_ref: TraitRef {
                args: Ty::list(&[Ty::alias(alias), Ty::BOOL]),
                ..trait_ref("Pair")
            },
        };
        let incompatible = Predicate {
            self_ty: Ty::UNIT,
            trait_ref: TraitRef {
                args: Ty::list(&[Ty::int(IntTy::U8), Ty::int(IntTy::U16)]),
                ..trait_ref("Pair")
            },
        };
        let vars = cx.vars.len();
        let projections = cx.projections.len();
        assert!(!cx.probe(|cx| cx.unify_predicates(actual, incompatible)));
        assert_eq!(cx.vars.len(), vars);
        assert_eq!(cx.projections.len(), projections);
        assert_eq!(cx.shallow(input), input);
        let expected = Predicate {
            trait_ref: TraitRef {
                args: Ty::list(&[Ty::int(IntTy::U8), Ty::BOOL]),
                ..incompatible.trait_ref
            },
            ..incompatible
        };
        assert!(cx.unify_predicates(actual, expected));
        assert!(!cx.projections.is_empty());
        assert!(cx.unify(input, Ty::int(IntTy::I32)));
        cx.select_obligations();
        assert!(
            !cx.diagnostics.is_empty(),
            "an incompatible committed output must still fail"
        );
    }

    #[test]
    fn nested_probes_roll_back_links_and_new_variables() {
        use super::Ctx;
        use crate::{IntTy, Ty};
        use flux_syntax::TextRange;
        let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() {}");
        let (sigs, diagnostics) = crate::signatures(&hir.items);
        assert!(diagnostics.is_empty());
        let (function, (body, source_map)) = hir.bodies.iter().next().unwrap();
        let owner = super::super::Owner {
            function: Some(function),
            closure_owner: crate::ClosureOwner::Function(function),
            module: hir.items.functions[function].loc.module,
            self_ty: None,
            generics: Vec::new(),
            consts: Vec::new(),
            is_unsafe: false,
            const_context: None,
            ret: Ty::UNIT,
            param_env: Vec::new(),
            unsized_params: Vec::new(),
            env_projections: Vec::new(),
            caller_projections: Vec::new(),
            self_trait: None,
        };
        let mut cx = Ctx::new(&hir.items, &sigs, owner, body, source_map);
        let range = TextRange::default();
        let (a, b, c) = (
            cx.new_var(false, range),
            cx.new_var(false, range),
            cx.new_var(false, range),
        );
        assert!(cx.unify(a, b));
        let root = cx.shallow(a);
        let vars = cx.vars.len();
        assert!(cx.probe(|cx| {
            assert!(cx.unify(b, c));
            let inner = cx.probe(|cx| {
                let d = cx.new_var(false, range);
                cx.unify(c, d) && cx.unify(d, Ty::BOOL) && cx.shallow(a) == Ty::BOOL
            });
            // The inner probe's value and variable are gone, the outer
            // probe's link is not.
            assert_eq!(cx.vars.len(), vars);
            assert_eq!(cx.shallow(a), cx.shallow(c));
            assert!(!matches!(cx.shallow(a).kind(), crate::TyKind::Bool));
            inner
        }));
        assert_eq!(cx.vars.len(), vars);
        assert_eq!(cx.undo.len(), 0);
        assert_eq!(cx.shallow(a), root);
        assert_eq!(cx.shallow(b), root);
        assert!(cx.unify(c, Ty::int(IntTy::I32)));
        assert_eq!(cx.shallow(a), root);
    }

    #[test]
    fn opaque_occurs_check_inside_probe_fails_without_binding_error() {
        use super::Ctx;
        use crate::ty::Ty;
        use flux_syntax::TextRange;

        let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() {}");
        let (sigs, diagnostics) = crate::signatures(&hir.items);
        assert!(diagnostics.is_empty());
        let (function, (body, source_map)) = hir.bodies.iter().next().unwrap();
        let owner = super::super::Owner {
            function: Some(function),
            closure_owner: crate::ClosureOwner::Function(function),
            module: hir.items.functions[function].loc.module,
            self_ty: None,
            generics: Vec::new(),
            consts: Vec::new(),
            is_unsafe: false,
            const_context: None,
            ret: Ty::UNIT,
            param_env: Vec::new(),
            unsized_params: Vec::new(),
            env_projections: Vec::new(),
            caller_projections: Vec::new(),
            self_trait: None,
        };
        let mut cx = Ctx::new(&hir.items, &sigs, owner, body, source_map);
        let range = TextRange::default();
        let opaque_var = cx.new_var(false, range);
        cx.own_opaques.push(opaque_var);

        let cyclic = Ty::tuple(&[opaque_var]);
        assert!(!cx.probe(|cx| cx.unify(opaque_var, cyclic)));
        assert!(cx.diagnostics.is_empty());
        assert_eq!(cx.shallow(opaque_var), opaque_var);
    }
}
