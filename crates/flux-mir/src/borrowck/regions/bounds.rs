//! Trait bound, projection, outlives, and closure region proving.

use super::*;

impl<'a> Cx<'a> {
    /// The slots of an instance of `ty`, a type in a bound's terms (whose
    /// own lifetimes are not written down, so fresh), for generic
    /// arguments `args` with slots `arg_vars`; `None` where they cannot
    /// be matched to the instance's type.
    pub(super) fn bound_slots(
        &mut self,
        ty: Ty,
        args: &[Ty],
        arg_vars: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        self.bound_slots_in(ty, &[], &[], args, arg_vars)
    }

    /// Erased-equal callable predicates cannot borrow each other's input
    /// occurrence rows. Identical duplicates describe the same contract.
    pub(super) fn callable_bound_inputs_unambiguous(
        &mut self,
        function: flux_hir::FunctionId,
        bounds: &[(flux_ty::Predicate, &[Region], TraitRefRegions)],
        range: TextRange,
    ) -> bool {
        // These keys live in the declaration's namespace. Caller projections
        // or concrete substitutions could conflate independent P/Q binders.
        let facts = flux_solve::traits::caller_projections_of(self.items, self.sigs, function);
        let keys: Vec<_> = bounds
            .iter()
            .map(|(predicate, _, _)| {
                if predicate.self_ty.has_infer() {
                    return None;
                }
                let key =
                    flux_solve::traits::normalize(self.items, self.sigs, &facts, predicate.self_ty);
                (!key.has_infer() && !key.has_error()).then_some(key)
            })
            .collect();
        for (index, (predicate, self_row, rows)) in bounds.iter().enumerate() {
            if flux_ty::fn_trait_kind(self.items, predicate.trait_ref.trait_).is_none() {
                continue;
            }
            if bounds[..index]
                .iter()
                .enumerate()
                .any(|(old_index, (old, old_self, old_rows))| {
                    let same = old == predicate
                        || (old.trait_ref == predicate.trait_ref
                            && keys[index].is_some()
                            && keys[index] == keys[old_index]);
                    same && (old_self != self_row || old_rows != rows)
                })
            {
                self.errors.push(Diagnostic::new(
                    range,
                    "closure input bound occurrence is ambiguous",
                ));
                return false;
            }
        }
        true
    }

    /// The slots of an instance of `ty`, as [`Cx::bound_slots`], whose
    /// own are `table`, in terms of an item's lifetimes `lifetimes`.
    pub(super) fn bound_slots_in(
        &mut self,
        ty: Ty,
        table: &[Region],
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        const HOLE: Var = Var::MAX;
        let late = self.late_inputs.clone();
        let mut map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => Some(lifetimes.get(i as usize).copied().unwrap_or(HOLE)),
            Region::Late(j) => Some(late.get(j as usize).copied().unwrap_or(HOLE)),
            Region::Erased => Some(HOLE),
        };
        let mut vars = self.instantiate_sig(ty, table, &mut map, args, arg_vars)?;
        for v in &mut vars {
            if *v == HOLE {
                *v = self.fresh();
                self.holes.insert(*v);
            }
        }
        Some(vars)
    }

    /// Maps the bound's own input slots through type substitution. Slots
    /// contributed by `T` are not higher-ranked slots: substituting `T =
    /// &u8` in `Fn(T, &u8) -> &u8` must still select the second input.
    pub(super) fn late_slots(
        &mut self,
        ty: Ty,
        inputs: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
    ) -> Vec<Var> {
        fn positions(
            cx: &mut Cx<'_>,
            ty: Ty,
            args: &[Ty],
            arg_vars: &[Vec<Var>],
            offset: &mut usize,
            out: &mut Vec<usize>,
        ) {
            let own = match ty.kind() {
                TyKind::Param(p) => {
                    *offset += arg_vars.get(p.index as usize).map_or(0, Vec::len);
                    return;
                }
                TyKind::Alias(_) => {
                    let normalized = cx.normalize(ty.subst(args));
                    *offset += cx.slots(normalized) as usize;
                    return;
                }
                TyKind::Ref(..) => 1,
                TyKind::Dynamic(object) => flux_ty::regions::object_own_slots(cx.items, object),
                TyKind::Adt(adt, _) => cx.items.structs[adt.strukt].generics.lifetimes.len(),
                TyKind::Opaque(o) => o.lifetimes as usize,
                TyKind::FnDef(def) => def.fixed_region_count(),
                TyKind::FnPtr(sig) => sig.regions.map_or(0, |r| r.free as usize),
                _ => 0,
            };
            for _ in 0..own {
                out.push(*offset);
                *offset += 1;
            }
            match ty.kind() {
                TyKind::Ref(_, t)
                | TyKind::RawPtr(_, t)
                | TyKind::Array(t, _)
                | TyKind::Slice(t) => positions(cx, t, args, arg_vars, offset, out),
                TyKind::Tuple(ts) | TyKind::Adt(_, ts) => {
                    for &t in ts {
                        positions(cx, t, args, arg_vars, offset, out);
                    }
                }
                TyKind::Closure(_, list) => positions(
                    cx,
                    flux_ty::ClosureArgs::split(list).upvars,
                    args,
                    arg_vars,
                    offset,
                    out,
                ),
                TyKind::Dynamic(object) => {
                    let items = cx.items;
                    for t in flux_ty::regions::object_region_types(items, object) {
                        positions(cx, t, args, arg_vars, offset, out);
                    }
                }
                TyKind::Opaque(flux_ty::OpaqueTy { args: ts, .. })
                | TyKind::FnDef(flux_ty::FnDefTy { args: ts, .. }) => {
                    for &t in ts {
                        positions(cx, t, args, arg_vars, offset, out);
                    }
                }
                TyKind::FnPtr(sig) => {
                    for &t in sig.regions.map_or(&[][..], |r| r.types) {
                        positions(cx, t, args, arg_vars, offset, out);
                    }
                }
                _ => {}
            }
        }
        let mut own = Vec::new();
        positions(self, ty, args, arg_vars, &mut 0, &mut own);
        own.into_iter()
            .map(|i| inputs.get(i).copied().unwrap_or(Var::MAX))
            .collect()
    }

    /// Match input slots against the early part of the item's signature.
    /// Type arguments keep their own rows and are checked by callable equality.
    pub(super) fn callback_uses_early_input(
        &mut self,
        def: flux_ty::FnDefTy,
        inputs: &[Var],
    ) -> Option<bool> {
        let regions = self.sigs.regions.fns.get(def.function)?;
        let signature = self.sigs.fns.get(def.function)?;
        let early = flux_ty::regions::method_early_lifetimes(self.items, self.sigs, def.function)?;
        let mut fixed = Vec::new();
        for (&ty, row) in signature.params.iter().zip(&regions.params) {
            let instance = ty.subst(def.args);
            if self.normalize(instance) != instance {
                return None;
            }
            flux_ty::regions::instantiate(
                self.items,
                ty,
                row,
                &mut |region| matches!(region, Region::Param(index) if early.contains(&index)),
                &|index| {
                    let arg = def.args[index as usize];
                    vec![false; flux_ty::regions::slots(self.items, arg)]
                },
                &mut fixed,
            );
        }
        if fixed.len() != inputs.len() {
            return None;
        }
        Some(fixed.into_iter().zip(inputs).any(|(fixed, input)| {
            fixed && (self.holes.contains(input) || self.late_inputs.contains(input))
        }))
    }

    /// Proves bound `p`, in the terms of an item whose lifetimes are
    /// `lifetimes` and generic arguments `args`, with slots `arg_vars`;
    /// the type it is on has slots `self_table`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prove_bound(
        &mut self,
        p: flux_ty::Predicate,
        self_table: &[Region],
        trait_regions: &TraitRefRegions,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        range: TextRange,
        depth: u32,
    ) {
        if let Some(goal) = self.prepare_bound(
            p,
            self_table,
            trait_regions,
            lifetimes,
            args,
            arg_vars,
            range,
            depth,
        ) {
            self.prove(
                goal.predicate,
                &goal.vars,
                &goal.lifetimes,
                goal.range,
                goal.depth,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_bound(
        &mut self,
        p: flux_ty::Predicate,
        self_table: &[Region],
        trait_regions: &TraitRefRegions,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        range: TextRange,
        depth: u32,
    ) -> Option<OrdinaryGoal> {
        // Early-bound regions belong to the item. Reject a universal input
        // that would have to fix such a region before the erased trait proof.
        if is_call_trait(self.items, p.trait_ref.trait_)
            && let TyKind::FnDef(def) = self.normalize(p.self_ty.subst(args)).kind()
        {
            let Some(regions) = self.sigs.regions.fns.get(def.function) else {
                self.errors.push(Diagnostic::new(
                    range,
                    "function item callback region metadata is not supported yet",
                ));
                return None;
            };
            if regions.callback_binder == flux_ty::regions::CallbackBinder::Unclassified {
                self.errors.push(Diagnostic::new(
                    range,
                    "function item callback region metadata is not supported yet",
                ));
                return None;
            }
            let ranked_owner = regions.owner != 0 && trait_regions.bound != 0;
            if regions.callback_binder == flux_ty::regions::CallbackBinder::SignatureBound
                || ranked_owner
            {
                let inputs = p.trait_ref.args.first().and_then(|&input| {
                    let table = trait_regions.args.first()?;
                    let inputs = self.bound_slots_in(input, table, lifetimes, args, arg_vars)?;
                    let late = self.late_slots(input, &inputs, args, arg_vars);
                    Some((inputs, late))
                });
                let unrepresented = inputs.is_none_or(|(inputs, late)| {
                    let higher_ranked = late
                        .iter()
                        .any(|v| self.holes.contains(v) || self.late_inputs.contains(v));
                    higher_ranked
                        && (ranked_owner
                            || trait_regions.bound != 0
                            || self.callback_uses_early_input(def, &inputs).unwrap_or(true))
                });
                if unrepresented {
                    let message = if ranked_owner {
                        "higher-ranked callbacks with owner lifetimes are not supported yet"
                    } else {
                        "higher-ranked callbacks with signature lifetime bounds are not supported yet"
                    };
                    let d = Diagnostic::new(range, message);
                    if !self.errors.contains(&d) {
                        self.errors.push(d);
                    }
                    return None;
                }
            }
        }
        // A closure's `Fn`-family bound: how the callee calls it.
        if flux_ty::fn_trait_kind(self.items, p.trait_ref.trait_).is_some()
            && let self_ty = self.normalize(p.self_ty.subst(args))
            && let TyKind::Closure(id, list) = self_ty.kind()
        {
            let n = self.slots(self_ty) as usize;
            let upvars = self
                .bound_slots_in(p.self_ty, self_table, lifetimes, args, arg_vars)
                .filter(|v| v.len() == n);
            let inputs = p.trait_ref.args.first().and_then(|&t| {
                let n = self.slots(self.normalize(t.subst(args))) as usize;
                let table = trait_regions.args.first().map_or(&[][..], |t| &**t);
                let old = std::mem::take(&mut self.late_inputs);
                let count = table
                    .iter()
                    .filter_map(|r| match r {
                        Region::Late(i) => Some(*i as usize + 1),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0);
                self.late_inputs = (0..count)
                    .map(|_| {
                        let v = self.fresh();
                        self.holes.insert(v);
                        v
                    })
                    .collect();
                let inputs = self
                    .bound_slots_in(t, table, lifetimes, args, arg_vars)
                    .filter(|v| v.len() == n);
                self.late_inputs = old;
                inputs
            });
            if let (Some(&ty), Some(inputs)) = (p.trait_ref.args.first(), &inputs) {
                let ty = self.normalize(ty.subst(args));
                let mut implied = Vec::new();
                flux_ty::regions::implied_outlives(self.items, self.sigs, ty, inputs, &mut implied);
                for relation in implied {
                    if let Outlives::Region(a, b) = relation
                        && self.holes.contains(&b)
                    {
                        self.hole_pairs.insert((a, b));
                    }
                }
            }
            // Prove the body against the original bound's output, including
            // fixed and static rows. Rebuilding only an erased Output alias
            // later cannot recover its original input/output lifetime link.
            let mut output = None;
            for (q, table) in &self.call_projections {
                if !self.is_fn_output(q.alias)
                    || q.alias.args.first() != Some(&p.self_ty)
                    || q.alias.args.get(1) != p.trait_ref.args.first()
                {
                    continue;
                }
                if output
                    .as_ref()
                    .is_some_and(|(old, row)| old != q || row != table)
                {
                    self.errors.push(Diagnostic::new(
                        range,
                        "closure output bound occurrence is ambiguous",
                    ));
                    return None;
                }
                output = Some((*q, table.clone()));
            }
            let ret = match (output, &inputs) {
                (Some((q, table)), Some(inputs)) => {
                    if table.len() != flux_ty::regions::slots(self.items, q.ty) as usize {
                        self.errors.push(Diagnostic::new(
                            range,
                            "closure output bound region rows do not match",
                        ));
                        return None;
                    }
                    let late = self.late_slots(p.trait_ref.args[0], inputs, args, arg_vars);
                    let old = std::mem::replace(&mut self.late_inputs, late);
                    let ret = self.bound_slots_in(q.ty, &table, lifetimes, args, arg_vars);
                    self.late_inputs = old;
                    let n = self.slots(self.normalize(q.ty.subst(args))) as usize;
                    match ret {
                        Some(row) if row.len() == n => Some(row),
                        _ => {
                            self.errors.push(Diagnostic::new(
                                range,
                                "closure output bound regions are not represented",
                            ));
                            return None;
                        }
                    }
                }
                _ => None,
            };
            self.closure_goal(
                id,
                list,
                upvars.as_deref(),
                inputs.as_deref(),
                ret.as_deref(),
                range,
            );
            return None;
        }
        // A binder on a combined where-clause also scopes over bounds such
        // as `F: Send`. The generic subject and the auto trait have no
        // occurrences of that binder, so prove their ordinary auto goal.
        let ranked = trait_regions.bound != 0
            && !(matches!(p.self_ty.kind(), TyKind::Param(_))
                && flux_solve::traits::is_auto_trait(self.items, p.trait_ref.trait_)
                && self_table.is_empty()
                && p.trait_ref.args.is_empty()
                && trait_regions.lifetimes.is_empty()
                && trait_regions.args.is_empty()
                && trait_regions.associated_inputs.is_empty());
        if ranked {
            let env = self.caller_region_goals();
            let goal = self.impl_region_goal_with_proof(
                p,
                self_table,
                trait_regions,
                lifetimes,
                args,
                arg_vars,
                Some((&env, depth)),
                false,
            );
            if goal
                .as_ref()
                .is_none_or(|goal| !self.impl_prove_super(goal, &env, depth))
            {
                self.errors.push(Diagnostic::new(
                    range,
                    "higher-ranked trait lifetime obligation cannot be proved",
                ));
            }
            return None;
        }
        let abstract_goal = matches!(
            self.normalize(p.self_ty.subst(args)).kind(),
            TyKind::Param(_) | TyKind::Alias(_)
        ) && !is_call_trait(self.items, p.trait_ref.trait_);
        let mut strict_map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        if abstract_goal
            && (trait_regions.lifetimes.len()
                != self.items.traits[p.trait_ref.trait_]
                    .generics
                    .lifetimes
                    .len()
                || trait_regions
                    .lifetimes
                    .iter()
                    .any(|&r| strict_map(r).is_none()))
        {
            self.errors.push(Diagnostic::new(
                range,
                "caller bound lifetime metadata is unavailable",
            ));
            return None;
        }
        let callable_rows = if is_call_trait(self.items, p.trait_ref.trait_) {
            Some(self.callable_output_rows(
                p,
                self_table,
                trait_regions,
                lifetimes,
                args,
                arg_vars,
                range,
            )?)
        } else {
            None
        };
        let mut header = Vec::with_capacity(1 + p.trait_ref.args.len());
        let mut vars = Vec::with_capacity(header.capacity());
        for (k, &t) in std::iter::once(&p.self_ty)
            .chain(p.trait_ref.args)
            .enumerate()
        {
            let table = if k == 0 {
                self_table
            } else {
                trait_regions.args.get(k - 1).map_or(&[][..], |t| t)
            };
            let slots = if let Some(rows) = &callable_rows {
                rows.get(k).cloned()
            } else if abstract_goal {
                self.instantiate_sig(t, table, &mut strict_map, args, arg_vars)
            } else {
                self.bound_slots_in(t, table, lifetimes, args, arg_vars)
            };
            let instance = self.normalize(t.subst(args));
            let Some(v) = slots.filter(|v| v.len() == self.slots(instance) as usize) else {
                if abstract_goal {
                    self.errors.push(Diagnostic::new(
                        range,
                        "caller bound lifetime metadata is unavailable",
                    ));
                }
                return None;
            };
            header.push(instance);
            vars.push(v);
        }
        let goal = flux_ty::Predicate {
            self_ty: header[0],
            trait_ref: flux_ty::TraitRef {
                args: Ty::list(&header[1..]),
                ..p.trait_ref
            },
        };
        let trait_lifetimes: Vec<Var> = trait_regions
            .lifetimes
            .iter()
            .map(|&r| match r {
                Region::Static => STATIC,
                Region::Param(i) => lifetimes
                    .get(i as usize)
                    .copied()
                    .unwrap_or_else(|| self.fresh()),
                Region::Erased | Region::Late(_) => self.fresh(),
            })
            .collect();
        Some(OrdinaryGoal {
            predicate: goal,
            vars,
            lifetimes: trait_lifetimes,
            range,
            depth,
        })
    }

    /// A rigid parameter or caller-declared region-free projection can use
    /// a unique generic-self blanket header. Every prerequisite is still
    /// proved; the wanted bound itself is never a caller assumption.
    pub(super) fn caller_abstract_blanket(
        &mut self,
        goal: flux_ty::Predicate,
    ) -> Option<(flux_hir::ImplId, Vec<Ty>)> {
        if matches!(goal.self_ty.kind(), TyKind::Param(_)) {
            let known = self.caller_region_goals();
            let mut candidates = Vec::new();
            for imp in
                self.sigs
                    .impl_index
                    .impls_for(self.items, goal.trait_ref.trait_, goal.self_ty)
            {
                if !matches!(self.sigs.impls[imp].kind(), TyKind::Param(_)) {
                    continue;
                }
                let Some(mut args) =
                    flux_solve::traits::match_impl(self.items, self.sigs, imp, goal)
                else {
                    continue;
                };
                // An original projection equation can determine parameters
                // absent from the impl head, such as the body in Response<B>.
                // Its owner inputs must already be bound by the caller.
                loop {
                    let mut changed = false;
                    for equation in self.sigs.impl_projections.get(imp).into_iter().flatten() {
                        if !equation.ty.subst(&args).has_error() {
                            continue;
                        }
                        let projected = Ty::alias(equation.alias).subst(&args);
                        let TyKind::Alias(alias) = projected.kind() else {
                            continue;
                        };
                        if projected.has_error()
                            || flux_ty::regions::has_projection_inputs(self.items, alias)
                            || !self.items.traits[alias.trait_]
                                .generics
                                .lifetimes
                                .is_empty()
                            || alias
                                .args
                                .iter()
                                .any(|&ty| ty.has_aliases() || self.slots(ty) != 0)
                        {
                            continue;
                        }
                        let owner = flux_ty::Predicate {
                            self_ty: alias.args[0],
                            trait_ref: flux_ty::TraitRef {
                                trait_: alias.trait_,
                                name: alias.trait_name,
                                args: Ty::list(&alias.args[1..]),
                            },
                        };
                        if !known.iter().any(|row| {
                            row.predicate == owner
                                && row.bound.is_empty()
                                && row.lifetimes.is_empty()
                                && row.vars.iter().all(Vec::is_empty)
                        }) {
                            continue;
                        }
                        if let TyKind::Param(parameter) = equation.ty.kind() {
                            let Some(argument) = args.get_mut(parameter.index as usize) else {
                                continue;
                            };
                            *argument = projected;
                            changed = true;
                            continue;
                        }
                        let Some(output) = self
                            .normalization
                            .projections()
                            .iter()
                            .find(|p| p.alias == alias)
                            .map(|p| p.ty)
                        else {
                            continue;
                        };
                        if output.has_error()
                            || output.has_aliases()
                            || output.has_opaques()
                            || self.slots(output) != 0
                        {
                            continue;
                        }
                        let mut bindings: Vec<_> = args
                            .iter()
                            .map(|&arg| (!arg.has_error()).then_some(arg))
                            .collect();
                        if flux_solve::traits::match_ty(equation.ty, output, &mut bindings) {
                            for (arg, binding) in args.iter_mut().zip(bindings) {
                                if arg.has_error()
                                    && let Some(binding) = binding
                                {
                                    *arg = binding;
                                    changed = true;
                                }
                            }
                        }
                    }
                    if !changed {
                        break;
                    }
                }
                if args.iter().all(|arg| !arg.has_error()) {
                    candidates.push((imp, args));
                }
            }
            return (candidates.len() == 1).then(|| candidates.remove(0));
        }
        let TyKind::Alias(alias) = goal.self_ty.kind() else {
            return None;
        };
        if flux_ty::regions::has_projection_inputs(self.items, alias)
            || !self.items.traits[alias.trait_]
                .generics
                .lifetimes
                .is_empty()
            || alias
                .args
                .iter()
                .any(|&ty| ty.has_aliases() || self.slots(ty) != 0)
        {
            return None;
        }
        let owner = flux_ty::Predicate {
            self_ty: alias.args[0],
            trait_ref: flux_ty::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: Ty::list(&alias.args[1..]),
            },
        };
        let known = self.caller_region_goals();
        if !known.iter().any(|known| {
            known.predicate == owner
                && known.bound.is_empty()
                && known.lifetimes.is_empty()
                && known.vars.iter().all(Vec::is_empty)
        }) {
            return None;
        }
        self.matching_impl(goal)
            .filter(|(imp, _)| matches!(self.sigs.impls[*imp].kind(), TyKind::Param(_)))
    }

    /// Try original caller predicates with their own region tables. Do not
    /// borrow metadata from an erased-equal predicate or from the callee.
    /// Closure bodies use the enclosing function's universal prefix, which
    /// closure region construction preserves as parent slots.
    pub(super) fn caller_bound(
        &mut self,
        goal: flux_ty::Predicate,
        vars: &[Vec<Var>],
        trait_lifetimes: &[Var],
        range: TextRange,
    ) -> bool {
        if vars
            .first()
            .is_some_and(|row| self.opaque_projection_root(goal.self_ty, row).is_some())
            && flux_solve::traits::alias_bounds(self.sigs, &[], goal.self_ty).contains(&goal)
        {
            let env = self.caller_region_goals();
            let requested = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            if self.impl_prove_super(&requested, &env, 0) {
                return true;
            }
        }
        let Some(f) = self.body.owner else {
            // Constants and declaration checks have no function owner.
            // Their callers supply the original region goals explicitly.
            let goal = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            return self.impl_prove_super(&goal, &self.family_goals.clone(), 0);
        };
        let Some(r) = self.sigs.regions.fns.get(f) else {
            return false;
        };
        let mut candidates = Vec::new();
        if let Some(flux_hir::Owner::Trait(owner)) = self.items.functions[f].owner
            && let Some(metadata) = self.sigs.regions.traits.get(owner)
            && metadata.names.len() == r.owner as usize
            && r.names.get(..metadata.names.len()) == Some(&metadata.names[..])
        {
            let predicate = flux_solve::traits::trait_self_predicate(self.items, owner);
            candidates.push((
                predicate,
                Box::default(),
                TraitRefRegions {
                    associated_inputs: Box::default(),
                    bound: 0,
                    lifetimes: (0..r.owner).map(Region::Param).collect(),
                    args: vec![Box::default(); predicate.trait_ref.args.len()].into(),
                },
            ));
        }
        if let Some(flux_hir::Owner::Impl(imp)) = self.items.functions[f].owner
            && let Some(block) = self.sigs.regions.impls.get(imp)
        {
            // The enclosing blanket impl already proves membership for
            // its own abstract Self. Concrete types still use ordinary impl
            // selection so a fresh value can instantiate fresh regions.
            if block.names.len() == r.owner as usize
                && r.names.get(..block.names.len()) == Some(&block.names[..])
                && let (Some(&self_ty), Some(&trait_ref)) =
                    (self.sigs.impls.get(imp), self.sigs.impl_traits.get(imp))
                && matches!(self_ty.kind(), TyKind::Param(_))
            {
                candidates.push((
                    flux_ty::Predicate { self_ty, trait_ref },
                    block.self_ty.clone(),
                    TraitRefRegions {
                        associated_inputs: Box::default(),
                        bound: 0,
                        lifetimes: block.trait_lifetimes.clone(),
                        args: block.trait_args.clone(),
                    },
                ));
            }
            for (i, &p) in self
                .sigs
                .impl_predicates
                .get(imp)
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let (Some(s), Some(t)) = (block.bound_selfs.get(i), block.bound_traits.get(i)) {
                    candidates.push((p, s.clone(), t.clone()));
                }
            }
        }
        for (i, &p) in self
            .sigs
            .fn_predicates
            .get(f)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if let (Some(s), Some(t)) = (r.bound_selfs.get(i), r.bound_traits.get(i)) {
                candidates.push((p, s.clone(), t.clone()));
            }
        }
        let items = self.items;
        let async_call = async_fn_trait_kind(items, goal.trait_ref.trait_).is_some();
        let kind = |trait_| {
            if async_call {
                async_fn_trait_kind(items, trait_)
            } else {
                flux_ty::fn_trait_kind(items, trait_)
            }
        };
        if kind(goal.trait_ref.trait_).is_none() {
            let known = self.caller_region_goals();
            if let Some(equalities) =
                self.caller_goal_equalities(&known, goal, vars, trait_lifetimes)
            {
                for (a, b) in equalities {
                    self.equate(a, b, self.proving, range);
                }
                return true;
            }
            if matches!(goal.self_ty.kind(), TyKind::Alias(_))
                && self.declared_region_free_bound(
                    &ImplRegionGoal {
                        predicate: goal,
                        vars: vars.to_vec(),
                        lifetimes: trait_lifetimes.to_vec(),
                        bound: Vec::new(),
                    },
                    &known,
                )
            {
                return true;
            }
        }
        for (p, self_table, tables) in candidates {
            let predicate = flux_ty::Predicate {
                self_ty: self.normalize(p.self_ty),
                trait_ref: flux_ty::TraitRef {
                    args: Ty::list(
                        &p.trait_ref
                            .args
                            .iter()
                            .map(|&t| self.normalize(t))
                            .collect::<Vec<_>>(),
                    ),
                    ..p.trait_ref
                },
            };
            let callable_supertrait = predicate.self_ty == goal.self_ty
                && predicate.trait_ref.args == goal.trait_ref.args
                && matches!(
                    (kind(predicate.trait_ref.trait_), kind(goal.trait_ref.trait_)),
                    (Some(source), Some(target)) if source <= target
                );
            if (predicate != goal && !callable_supertrait)
                || tables.lifetimes.len() != trait_lifetimes.len()
                || tables.lifetimes.len()
                    != self.items.traits[p.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .len()
                || vars.len() != 1 + p.trait_ref.args.len()
            {
                continue;
            }
            let callable = kind(p.trait_ref.trait_).is_some();
            let count = tables.args.iter().map(|row| row.len()).sum::<usize>();
            let erased_vars = self.fresh_list(if callable { count as u32 } else { 0 });
            let mut erased = erased_vars.iter().copied();
            let mut late = FxHashMap::default();
            if callable {
                for &region in self_table.iter().chain(tables.args.iter().flatten()) {
                    if let Region::Late(index) = region {
                        late.entry(index).or_insert_with(|| self.fresh());
                    }
                }
            }
            let mut map = |region| match region {
                Region::Static => Some(STATIC),
                Region::Param(i) if (i as usize) < r.names.len() => Some(1 + i),
                Region::Erased if callable => erased.next(),
                Region::Late(i) if callable => late.get(&i).copied(),
                _ => None,
            };
            let Some(lifetimes) = tables
                .lifetimes
                .iter()
                .map(|&r| map(r))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let mut equalities: Vec<_> = lifetimes
                .into_iter()
                .zip(trait_lifetimes.iter().copied())
                .collect();
            let mut complete = true;
            for (i, &ty) in std::iter::once(&p.self_ty)
                .chain(p.trait_ref.args)
                .enumerate()
            {
                let table = if i == 0 {
                    Some(&self_table)
                } else {
                    tables.args.get(i - 1)
                };
                let Some(known) =
                    table.and_then(|t| self.instantiate_sig(ty, t, &mut map, &[], &[]))
                else {
                    complete = false;
                    break;
                };
                if known.len() != vars[i].len() {
                    complete = false;
                    break;
                }
                equalities.extend(known.into_iter().zip(vars[i].iter().copied()));
            }
            // A required universal input cannot be supplied by fixing it to
            // a caller lifetime. Only original source binders may be freshly
            // instantiated at every invocation.
            if callable
                && equalities.iter().any(|&(source, wanted)| {
                    self.holes.contains(&wanted)
                        && !self.holes.contains(&source)
                        && !late.values().any(|&binder| binder == source)
                        && !erased_vars.contains(&source)
                })
            {
                continue;
            }
            let mut binder_targets = FxHashMap::default();
            if callable
                && equalities.iter().any(|&(source, wanted)| {
                    if !late.values().any(|&binder| binder == source)
                        && !erased_vars.contains(&source)
                    {
                        return false;
                    }
                    let Some(previous) = binder_targets.insert(source, wanted) else {
                        return false;
                    };
                    previous != wanted
                        && (self.holes.contains(&previous) || self.holes.contains(&wanted))
                        && !(self.hole_pairs.contains(&(previous, wanted))
                            && self.hole_pairs.contains(&(wanted, previous)))
                })
            {
                continue;
            }
            // Captures and inputs are universals of the closure body, not
            // the enclosing function. Export their required relationship to
            // the parent row; the closure's construction/call proves it.
            let exported = self.body.upvars.is_some();
            if !complete || (!exported && !self.caller_equalities_fit(&equalities)) {
                continue;
            }
            // These are requirements, never new header assumptions. The final
            // solver still checks constraints generated after this call.
            for (a, b) in equalities {
                self.equate(a, b, self.proving, range);
            }
            return true;
        }
        // A caller may acquire its callable contract through a regular
        // supertrait. Elaborate that declaration after checking direct bounds.
        if kind(goal.trait_ref.trait_).is_some() {
            let known = self.caller_region_goals();
            if let Some(equalities) =
                self.caller_goal_equalities(&known, goal, vars, trait_lifetimes)
            {
                for (a, b) in equalities {
                    self.equate(a, b, self.proving, range);
                }
                return true;
            }
        }
        self.caller_family_bound(goal, vars, trait_lifetimes, range)
    }

    /// Match represented assumptions without adding an inconsistent candidate.
    pub(super) fn caller_goal_equalities(
        &self,
        known: &[ImplRegionGoal],
        goal: flux_ty::Predicate,
        vars: &[Vec<Var>],
        trait_lifetimes: &[Var],
    ) -> Option<Vec<(Var, Var)>> {
        let callable = is_call_trait(self.items, goal.trait_ref.trait_);
        'candidate: for scheme in known.iter().filter(|known| known.predicate == goal) {
            if scheme.lifetimes.len() != trait_lifetimes.len()
                || scheme.vars.len() != vars.len()
                || scheme
                    .vars
                    .iter()
                    .zip(vars)
                    .any(|(a, b)| a.len() != b.len())
            {
                continue;
            }
            let mut instantiated = FxHashMap::default();
            let mut equalities = Vec::new();
            for (a, b) in scheme
                .lifetimes
                .iter()
                .copied()
                .zip(trait_lifetimes.iter().copied())
                .chain(
                    scheme
                        .vars
                        .iter()
                        .zip(vars)
                        .flat_map(|(a, b)| a.iter().copied().zip(b.iter().copied())),
                )
            {
                if scheme.bound.contains(&a) {
                    if let Some(&old) = instantiated.get(&a) {
                        if callable
                            && old != b
                            && (self.holes.contains(&old) || self.holes.contains(&b))
                            && !(self.hole_pairs.contains(&(old, b))
                                && self.hole_pairs.contains(&(b, old)))
                        {
                            continue 'candidate;
                        }
                        equalities.push((old, b));
                    } else {
                        instantiated.insert(a, b);
                    }
                } else {
                    if callable && self.holes.contains(&b) && !self.holes.contains(&a) {
                        continue 'candidate;
                    }
                    equalities.push((a, b));
                }
            }
            // A closure exports requirements on parent rows, exactly as the
            // direct-bound path above. Its creator checks the relationships.
            if self.body.upvars.is_some() || self.caller_equalities_fit(&equalities) {
                return Some(equalities);
            }
        }
        None
    }

    pub(super) fn trait_has_ranked_super(
        &self,
        id: flux_hir::TraitId,
        seen: &mut FxHashSet<flux_hir::TraitId>,
    ) -> bool {
        if !seen.insert(id) {
            return false;
        }
        self.sigs
            .regions
            .traits
            .get(id)
            .is_some_and(|r| r.supertraits.iter().any(|s| s.bound != 0))
            || self.sigs.traits.get(id).is_some_and(|s| {
                s.supertraits
                    .iter()
                    .any(|p| self.trait_has_ranked_super(p.trait_, seen))
            })
    }

    pub(super) fn requires_lifetime_proof(
        &self,
        goal: flux_ty::Predicate,
        seen: &mut FxHashSet<flux_ty::Predicate>,
        depth: u32,
    ) -> bool {
        if !seen.insert(goal) {
            return false;
        }
        // Nested coroutine witnesses and their structural containers can be
        // deep without introducing a lifetime condition. Exhaustion remains
        // conservative, and the seen set terminates repeated predicates.
        if depth > DECLARATION_RECURSION_LIMIT {
            return true;
        }
        if self.trait_has_ranked_super(goal.trait_ref.trait_, &mut FxHashSet::default()) {
            return true;
        }
        if let Some(requirements) = self.structural_requirements(goal) {
            return requirements.into_iter().any(|required| {
                let required = flux_ty::Predicate {
                    self_ty: self.normalize(required.self_ty),
                    ..required
                };
                self.requires_lifetime_proof(required, seen, depth + 1)
            });
        }
        // An unresolved output must not hide a header's lifetime requirements.
        // Only consumers that bind rows require complete arguments.
        let selected = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            self.normalization.memberships(),
            self.normalization.projections(),
            &self.unsized_params,
        )
        .candidate(goal);
        let Some((imp, args)) = selected else {
            return false;
        };
        let Some(regions) = self.sigs.regions.impls.get(imp) else {
            // A selected header without its conditions cannot justify a skip.
            return true;
        };
        // Erased selection cannot discharge constants or repeated lifetime
        // parameters in an impl header. Their occurrence rows need bind_impl.
        if !header_patterns::independent_header_regions(regions) {
            return true;
        }
        if !regions.bounds.is_empty()
            || !regions.projection_bounds.is_empty()
            || regions.bound_traits.iter().any(|t| t.bound != 0)
        {
            return true;
        }
        self.sigs.impl_predicates.get(imp).is_some_and(|preds| {
            preds
                .iter()
                .any(|p| self.requires_lifetime_proof(p.subst(&args), seen, depth + 1))
        })
    }

    /// Reconstruct original caller assumptions, including ordinary bounds
    /// needed by an impl that forwards a higher-ranked callback contract.
    pub(super) fn caller_region_goals(&mut self) -> Vec<ImplRegionGoal> {
        self.caller_region_goals_excluding(&[])
    }

    /// An input selection cannot use its own normalized bound as evidence.
    pub(super) fn caller_region_goals_excluding(
        &mut self,
        excluded: &[flux_ty::Predicate],
    ) -> Vec<ImplRegionGoal> {
        if let Some(goals) = &self.caller_goals_in_progress {
            return goals.clone();
        }
        if self.body.constant_owner.is_some() {
            return self.family_goals.clone();
        }
        let Some(function) = self.body.owner else {
            return Vec::new();
        };
        let Some(regions) = self.sigs.regions.fns.get(function) else {
            return Vec::new();
        };
        let lifetimes = (0..regions.names.len())
            .map(|i| 1 + i as u32)
            .collect::<Vec<_>>();
        let mut written = Vec::new();
        match self.items.functions[function].owner {
            Some(flux_hir::Owner::Trait(id)) => {
                let predicate = flux_solve::traits::trait_self_predicate(self.items, id);
                let owner = regions.owner;
                written.push((
                    predicate,
                    Box::default(),
                    TraitRefRegions {
                        associated_inputs: Box::default(),
                        bound: 0,
                        lifetimes: (0..owner).map(Region::Param).collect(),
                        args: vec![Box::default(); predicate.trait_ref.args.len()].into(),
                    },
                ));
                if let Some(predicates) = self.sigs.trait_predicates.get(id)
                    && !predicates.is_empty()
                    && let Some((subjects, traits, _)) =
                        flux_ty::regions::trait_bound_regions(self.items, self.sigs, id)
                    && predicates.len() == subjects.len()
                    && predicates.len() == traits.len()
                {
                    written.extend(
                        predicates
                            .iter()
                            .copied()
                            .zip(subjects)
                            .zip(traits)
                            .map(|((predicate, subject), traits)| (predicate, subject, traits)),
                    );
                }
            }
            Some(flux_hir::Owner::Impl(id)) => {
                if let Some(block) = self.sigs.regions.impls.get(id) {
                    for (i, &p) in self
                        .sigs
                        .impl_predicates
                        .get(id)
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        if let (Some(row), Some(tr)) =
                            (block.bound_selfs.get(i), block.bound_traits.get(i))
                        {
                            written.push((p, row.clone(), tr.clone()));
                        }
                    }
                }
            }
            None => {}
        }
        for (i, &p) in self
            .sigs
            .fn_predicates
            .get(function)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if let (Some(row), Some(tr)) = (regions.bound_selfs.get(i), regions.bound_traits.get(i))
            {
                written.push((p, row.clone(), tr.clone()));
            }
        }
        if !excluded.is_empty() {
            let canonical = |p: flux_ty::Predicate| flux_ty::Predicate {
                self_ty: self.normalize(p.self_ty),
                trait_ref: flux_ty::TraitRef {
                    args: Ty::list(
                        &p.trait_ref
                            .args
                            .iter()
                            .map(|&t| self.normalize(t))
                            .collect::<Vec<_>>(),
                    ),
                    ..p.trait_ref
                },
            };
            let excluded: Vec<_> = excluded.iter().copied().map(canonical).collect();
            written.retain(|(predicate, _, _)| !excluded.contains(&canonical(*predicate)));
        }
        self.caller_goals_in_progress = Some(Vec::new());
        let goals = self.original_region_goals(written, &lifetimes);
        self.caller_goals_in_progress = None;
        self.close_known();
        goals
    }

    /// Build only original assumptions, retrying projections whose input
    /// memberships are written later in the declaration.
    pub(super) fn original_region_goals(
        &mut self,
        mut pending: Vec<(flux_ty::Predicate, Box<[Region]>, TraitRefRegions)>,
        lifetimes: &[Var],
    ) -> Vec<ImplRegionGoal> {
        let caller = self.caller_goals_in_progress.is_some();
        let mut goals = Vec::new();
        while !pending.is_empty() {
            let count = pending.len();
            let mut remaining = Vec::new();
            for (predicate, row, traits) in pending {
                if let Some(goal) = self.impl_region_goal_with_inputs(
                    predicate,
                    &row,
                    &traits,
                    lifetimes,
                    &[],
                    &[],
                    None,
                    true,
                    Some(&goals),
                    None,
                ) {
                    let _ = self.impl_super_goals(goal, &mut goals, 0);
                    self.family_goals = goals.clone();
                    if caller {
                        self.caller_goals_in_progress = Some(goals.clone());
                    }
                } else {
                    remaining.push((predicate, row, traits));
                }
            }
            if remaining.len() == count {
                break;
            }
            pending = remaining;
        }
        goals
    }

    /// Avoid choosing the first erased-equal candidate when its equality
    /// already contradicts the original header. Fresh call variables can be
    /// connected to universals through argument and earlier call constraints.
    pub(super) fn caller_equalities_fit(&self, equalities: &[(Var, Var)]) -> bool {
        self.caller_equalities_fit_before(
            equalities,
            self.universal.len(),
            UniversalRelationMode::Rigid,
        )
    }

    /// Original rigid endpoints must retain their original relations. A scoped
    /// callback's placeholders have separate input-WF escape checks; inferred
    /// data slots in those inputs are not additional rigid universals. Scoped
    /// closure proofs defer only the same represented requirements exported by
    /// the final closure check; their creator/call must still discharge them.
    pub(super) fn caller_equalities_fit_before(
        &self,
        equalities: &[(Var, Var)],
        universals: usize,
        mode: UniversalRelationMode,
    ) -> bool {
        if universals <= 1 {
            return true;
        }
        let mut trial: FxHashMap<Var, Slots> = FxHashMap::default();
        for &(a, b) in equalities {
            if a != b {
                trial.entry(a).or_default().push(b);
                trial.entry(b).or_default().push(a);
            }
        }
        let mut cache = self.caller_reachability.borrow_mut();
        let CallerReachability { edges, baseline } = &mut *cache;
        let vars = self.vars as usize;
        edges.prepare(vars, &self.constraints);
        let mut pending = Vec::new();
        let mut visited = Vec::new();

        // Scoped binders can change the active roots. Large domains use a
        // single scratch row so the cache cannot grow with roots times slots.
        let words = vars.div_ceil(64);
        let cacheable = matches!(mode, UniversalRelationMode::Rigid)
            && universals == self.universal.len()
            && universals.saturating_mul(words) <= 1_048_576;
        if !cacheable {
            let mut seen = BitSet::new_empty(vars);
            for (i, &(start, _)) in self.universal.iter().take(universals).enumerate() {
                if self.known(i as u32, 0) {
                    continue;
                }
                seen.words.fill(0);
                pending.push(start);
                if !self.walk_caller_edges(
                    edges,
                    &mut pending,
                    &trial,
                    i as u32,
                    universals,
                    mode,
                    |v| !seen.set(v as usize, true),
                ) {
                    return false;
                }
            }
            return true;
        }
        if !baseline.as_ref().is_some_and(|base| {
            base.roots
                .iter()
                .copied()
                .eq(self.universal.iter().map(|&(v, _)| v))
        }) {
            *baseline = Some(CallerBaseline {
                roots: self.universal.iter().map(|&(v, _)| v).collect(),
                rows: (0..universals).map(|_| BitSet::new_empty(vars)).collect(),
                checked_edges: 0,
                fits: true,
            });
        }
        let baseline = baseline.as_mut().unwrap();
        if !baseline.fits {
            return false;
        }
        let no_trial = FxHashMap::default();
        for (i, (&start, seen)) in baseline.roots.iter().zip(&mut baseline.rows).enumerate() {
            if self.known(i as u32, 0) {
                continue;
            }
            seen.words.resize(words, 0);
            if !seen.contains(start as usize) {
                pending.push(start);
            }
            pending.extend(
                self.constraints[baseline.checked_edges..]
                    .iter()
                    .filter_map(|edge| seen.contains(edge.sup as usize).then_some(edge.sub)),
            );
            if !self.walk_caller_edges(
                edges,
                &mut pending,
                &no_trial,
                i as u32,
                universals,
                mode,
                |v| !seen.set(v as usize, true),
            ) {
                baseline.fits = false;
                return false;
            }
        }
        baseline.checked_edges = self.constraints.len();

        for (i, seen) in baseline.rows.iter_mut().enumerate() {
            if self.known(i as u32, 0) {
                continue;
            }
            // A new path must use a trial edge out of the base reachable set.
            pending.extend(
                trial
                    .iter()
                    .filter(|&(v, _)| seen.contains(*v as usize))
                    .flat_map(|(_, next)| next.iter().copied()),
            );
            let fits = self.walk_caller_edges(
                edges,
                &mut pending,
                &trial,
                i as u32,
                universals,
                mode,
                |v| {
                    if seen.set(v as usize, true) {
                        return false;
                    }
                    visited.push(v);
                    true
                },
            );
            for v in visited.drain(..) {
                seen.remove(v as usize);
            }
            if !fits {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_caller_edges(
        &self,
        edges: &CallerEdges,
        pending: &mut Vec<Var>,
        trial: &FxHashMap<Var, Slots>,
        source: u32,
        universals: usize,
        mode: UniversalRelationMode,
        mut visit: impl FnMut(Var) -> bool,
    ) -> bool {
        while let Some(v) = pending.pop() {
            if !visit(v) {
                continue;
            }
            if let Some(&target) = self.universal_of.get(&v) {
                if (target as usize) < universals
                    && !self.known(source, target)
                    && !(matches!(mode, UniversalRelationMode::ClosureRequirements)
                        && self.closure_relation(source, target).is_some())
                {
                    return false;
                }
                if target == 0 {
                    // A caller that can provide `source: 'static` provides
                    // every outlives relation from that source. In a closure
                    // this can be an exported requirement, including when
                    // some proof-only universals have no closure slot.
                    pending.clear();
                    return true;
                }
                pending.extend(
                    self.known_edges[target as usize]
                        .iter()
                        .map(|&k| self.universal[k as usize].0),
                );
            }
            if let Some(neighbors) = trial.get(&v) {
                pending.extend_from_slice(neighbors);
            }
            pending.extend(edges.below(&self.constraints, v));
        }
        true
    }

    /// Proves `goal`, whose self type and trait arguments have slots
    /// `vars`, by the `impl` block for its types, as rustc's trait
    /// selection does in the borrow checker: the block is chosen by
    /// types alone, then its header's lifetimes and its bounds, and
    /// those of the blocks its own bounds choose, constrain the goal's.
    /// Caller bounds on abstract types must prove the region contract too.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prove_step(
        &mut self,
        goal: flux_ty::Predicate,
        vars: &[Vec<Var>],
        trait_lifetimes: &[Var],
        range: TextRange,
        depth: u32,
        parent: Option<usize>,
        work: &mut OrdinaryWork,
    ) {
        let (items, sigs) = (self.items, self.sigs);
        // Earlier obligations in this work frame can resolve a projection
        // after the goal's occurrence rows were prepared.
        let normalized = flux_ty::Predicate {
            self_ty: self.normalize(goal.self_ty),
            trait_ref: flux_ty::TraitRef {
                args: Ty::list(
                    &goal
                        .trait_ref
                        .args
                        .iter()
                        .map(|&ty| self.normalize(ty))
                        .collect::<Vec<_>>(),
                ),
                ..goal.trait_ref
            },
        };
        if normalized != goal {
            let types = std::iter::once(normalized.self_ty)
                .chain(normalized.trait_ref.args.iter().copied());
            if types
                .zip(vars)
                .any(|(ty, row)| self.slots(ty) as usize != row.len())
            {
                self.errors.push(Diagnostic::new(
                    range,
                    "resolved trait goal region rows do not match",
                ));
                return;
            }
        }
        let goal = normalized;
        // An associated value may carry its owner's region rows while still
        // having a region-independent Sized contract from its declaration.
        if items.traits[goal.trait_ref.trait_].lang == Some(flux_intern::sym::sized)
            && flux_solve::traits::holds(items, sigs, &[], goal)
        {
            return;
        }
        if matches!(goal.self_ty.kind(), TyKind::Dynamic(object) if object.callable.is_some())
            && flux_ty::fn_trait_kind(items, goal.trait_ref.trait_).is_some()
        {
            let requested = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            let env = self.caller_region_goals();
            if !self.impl_prove_super(&requested, &env, depth) {
                self.errors.push(Diagnostic::new(
                    range,
                    "callable object input region requirements cannot be proved",
                ));
            }
            return;
        }
        let dynamic_object = matches!(goal.self_ty.kind(), TyKind::Dynamic(object)
            if flux_ty::fn_trait_kind(items, object.trait_).is_none());
        let pointer_callback = flux_ty::fn_trait_kind(items, goal.trait_ref.trait_).is_some()
            && matches!(goal.self_ty.kind(), TyKind::FnPtr(sig) if sig.regions.is_some());
        // A callable may capture abstract types with zero region slots. Its
        // ordinary impl can still require those types to outlive a bound.
        let ordinary_callable = flux_ty::fn_trait_kind(items, goal.trait_ref.trait_).is_none()
            && matches!(goal.self_ty.kind(), TyKind::Closure(..) | TyKind::FnDef(_));
        // Structural Send/Sync on a reference depends on the referent. If its
        // row is empty, the borrow's own region adds no proof requirement.
        let structural_reference = items.traits[goal.trait_ref.trait_]
            .lang
            .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            && matches!(goal.self_ty.kind(), TyKind::Ref(_, inner)
                if matches!(inner.kind(), TyKind::Adt(..))
                    && !inner.has_params() && !inner.has_aliases() && !inner.has_opaques()
                    && self.slots(inner) == 0)
            && matches!(vars, [row] if row.len() == 1)
            && self.structural_requirements(goal).is_some();
        if !dynamic_object
            && !pointer_callback
            && !ordinary_callable
            && trait_lifetimes.is_empty()
            && (structural_reference || vars.iter().all(|v| v.is_empty()))
            && !self.requires_lifetime_proof(goal, &mut FxHashSet::default(), 0)
        {
            return;
        }
        if let TyKind::Opaque(opaque) = goal.self_ty.kind() {
            // Structural auto traits often depend only on captured types. A
            // hidden reference's region matters only when a selected impl
            // introduces an outlives requirement; retain the full proof then.
            if flux_solve::traits::is_auto_trait(items, goal.trait_ref.trait_)
                && !self.requires_lifetime_proof(goal, &mut FxHashSet::default(), 0)
                && flux_solve::traits::holds(items, sigs, self.normalization.memberships(), goal)
            {
                return;
            }
            let own = vars.first().map_or(&[][..], Vec::as_slice);
            let known = self.opaque_bound_goals(opaque, own);
            // Original callable bounds can introduce ranked universals. Their
            // complete relation must be closed before comparing memberships.
            self.close_known();
            let Some(known) = known else {
                self.errors.push(Diagnostic::new(
                    range,
                    "opaque bound region metadata cannot be resolved",
                ));
                return;
            };
            let wanted = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            let satisfied = if known.iter().any(|bound| bound.predicate == goal) {
                if let Some(equalities) =
                    self.caller_goal_equalities(&known, goal, vars, trait_lifetimes)
                {
                    for (a, b) in equalities {
                        self.equate(a, b, self.proving, range);
                    }
                    true
                } else {
                    false
                }
            } else {
                let mut env = self.caller_region_goals();
                env.extend(known.iter().cloned());
                self.impl_prove_super(&wanted, &env, depth)
            };
            if !satisfied {
                self.errors.push(Diagnostic::new(
                    range,
                    "opaque bound lifetime obligation cannot be proved",
                ));
            }
            return;
        }
        if dynamic_object {
            let requested = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            let Some(bounds) = self.object_super_goals(&requested) else {
                self.errors.push(Diagnostic::new(
                    range,
                    "trait object region metadata cannot be resolved",
                ));
                return;
            };
            if bounds.iter().any(|bound| bound.predicate == goal) {
                // Object formation does not establish every type-outlives
                // requirement of using its principal (for example Foo<T>:Any).
                if self.object_membership_outlives(&requested).is_none() {
                    self.errors.push(Diagnostic::new(
                        range,
                        "trait object membership lifetime metadata cannot be resolved",
                    ));
                    return;
                }
                let Some(equalities) =
                    self.caller_goal_equalities(&bounds, goal, vars, trait_lifetimes)
                else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "trait object lifetime obligation cannot be proved",
                    ));
                    return;
                };
                for (a, b) in equalities {
                    self.equate(a, b, self.proving, range);
                }
                return;
            }
        }
        // Callable bounds may fix input rows to the enclosing method's
        // lifetimes, including inherited associated values. Check those rows
        // against the caller contract before using its abstract callable.
        if is_call_trait(items, goal.trait_ref.trait_)
            && matches!(goal.self_ty.kind(), TyKind::Param(_) | TyKind::Alias(_))
        {
            if !self.caller_bound(goal, vars, trait_lifetimes, range) {
                self.errors.push(Diagnostic::new(
                    range,
                    "caller callable lifetime obligation cannot be proved",
                ));
            }
            return;
        }
        let mut caller_blanket = None;
        if matches!(goal.self_ty.kind(), TyKind::Param(_) | TyKind::Alias(_)) {
            if self.caller_bound(goal, vars, trait_lifetimes, range) {
                return;
            }
            caller_blanket = self.caller_abstract_blanket(goal);
            let represented_blanket = matches!(goal.self_ty.kind(),TyKind::Alias(alias)if flux_ty::regions::has_projection_inputs(self.items, alias))
                && (flux_solve::traits::select_impl(items, sigs, goal).is_some()
                    || self.family_blanket_impl(goal).is_some());
            let represented_blanket = represented_blanket || caller_blanket.is_some();
            if !represented_blanket {
                self.errors.push(Diagnostic::new(
                    range,
                    "caller bound lifetime obligation cannot be proved",
                ));
                return;
            }
        }
        if flux_ty::fn_trait_kind(items, goal.trait_ref.trait_).is_some()
            && let TyKind::FnPtr(sig) = goal.self_ty.kind()
            && sig.regions.is_some()
        {
            let own = vars.first().map_or(&[][..], Vec::as_slice);
            let flat = vars.get(1).map_or(&[][..], Vec::as_slice);
            let Some(&tuple) = goal.trait_ref.args.first() else {
                return;
            };
            let TyKind::Tuple(input_types) = tuple.kind() else {
                return;
            };
            let mut inputs = Vec::new();
            let mut at = 0;
            for &ty in input_types {
                let n = self.slots(ty) as usize;
                let Some(row) = flat.get(at..at + n) else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "function pointer callback region metadata is not supported yet",
                    ));
                    return;
                };
                inputs.push(row.to_vec());
                at += n;
            }
            if self
                .pointer_inputs(sig, own, input_types, &inputs, range)
                .is_none()
            {
                self.errors.push(Diagnostic::new(
                    range,
                    "function pointer callback region metadata is not supported yet",
                ));
            }
            return;
        }
        if self.structural_requirements(goal).is_some() {
            let wanted = ImplRegionGoal {
                predicate: goal,
                vars: vars.to_vec(),
                lifetimes: trait_lifetimes.to_vec(),
                bound: Vec::new(),
            };
            let env = self.caller_region_goals();
            if !self.impl_prove_super(&wanted, &env, depth) {
                self.errors.push(Diagnostic::new(
                    range,
                    "structural auto-trait lifetime obligation cannot be proved",
                ));
            }
            return;
        }
        // Caller predicates may constrain compound self types too, such as
        // `&'a Q: Into<K>`. Selecting a blanket impl first would invent its
        // prerequisites instead of using the contract the caller supplied.
        if self.caller_bound(goal, vars, trait_lifetimes, range) {
            return;
        }
        // Builtin callable contracts have dedicated closure/function proofs.
        // Ordinary blanket impls on these values still carry real lifetime
        // bounds (for example F: 'static), which must not be skipped.
        if matches!(goal.self_ty.kind(), TyKind::Infer(_))
            || (matches!(goal.self_ty.kind(), TyKind::Closure(..) | TyKind::FnDef(_))
                && flux_ty::fn_trait_kind(items, goal.trait_ref.trait_).is_some())
        {
            return;
        }
        let selected = flux_solve::traits::select_impl(items, sigs, goal);
        let Some((imp, impl_args)) = selected
            .as_ref()
            .filter(|(_, args)| args.iter().all(|ty| !ty.has_error()))
            .cloned()
            .or_else(|| self.matching_impl(goal))
            .or(selected)
            .or_else(|| self.family_blanket_impl(goal))
            .or(caller_blanket)
        else {
            if dynamic_object || self.requires_lifetime_proof(goal, &mut FxHashSet::default(), 0) {
                self.errors.push(Diagnostic::new(
                    range,
                    "trait lifetime impl selection cannot be resolved",
                ));
            }
            return;
        };
        let Some(regions) = sigs.regions.impls.get(imp) else {
            self.errors.push(Diagnostic::new(
                range,
                "impl lifetime metadata is unavailable",
            ));
            return;
        };
        if let Err(message) = work.check_expansion(goal, imp, parent) {
            self.errors.push(Diagnostic::new(range, message));
            return;
        }
        let header: Vec<Ty> = std::iter::once(goal.self_ty)
            .chain(goal.trait_ref.args.iter().copied())
            .collect();
        // These assumptions belong to the caller, never to the selected
        // required goal. Saved projection inputs may use earlier header
        // bindings to match a concrete associated output without inversion.
        let selection_env = self.caller_region_goals();
        let Some(binding) = self.bind_impl(
            imp,
            &impl_args,
            &header,
            vars,
            trait_lifetimes,
            range,
            depth,
            Some(&selection_env),
        ) else {
            self.errors.push(Diagnostic::new(
                range,
                "impl lifetime header cannot be instantiated",
            ));
            return;
        };
        // Lifetimes and types the header does not name are free.
        let lifetimes: Vec<Var> = binding
            .lifetimes
            .into_iter()
            .map(|l| l.unwrap_or_else(|| self.fresh()))
            .collect();
        let mut type_vars = Vec::with_capacity(binding.types.len());
        for (j, t) in binding.types.into_iter().enumerate() {
            let vars = match t {
                Some(vars) => vars,
                None => {
                    // A parameter known through an associated equality has the
                    // output's slots. Its projection inputs are not stored in it.
                    let n = self.slots(self.normalize(impl_args[j]));
                    self.fresh_list(n)
                }
            };
            type_vars.push(vars);
        }
        let map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        for p in regions.bounds.iter() {
            match *p {
                Outlives::Region(a, b) => {
                    if let (Some(a), Some(b)) = (map(a), map(b)) {
                        self.outlives(a, b, self.proving, range);
                    } else {
                        self.errors.push(Diagnostic::new(
                            range,
                            "impl outlives condition is not represented",
                        ));
                    }
                }
                Outlives::Type(t, region_target) => {
                    let Some(b) = map(region_target) else {
                        self.errors.push(Diagnostic::new(
                            range,
                            "impl type-outlives condition is not represented",
                        ));
                        continue;
                    };
                    let occurrences = flux_ty::regions::type_projection_outlives(
                        items,
                        sigs,
                        sigs.impls[imp],
                        &regions.self_ty,
                    );
                    let mut handled = false;
                    for occurrence in occurrences
                        .iter()
                        .filter(|o| o.ty == t && o.target == region_target)
                    {
                        handled = true;
                        let Some(row) = self.instantiate_sig(
                            t,
                            &occurrence.regions,
                            &mut |region| map(region),
                            &impl_args,
                            &type_vars,
                        ) else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "impl associated output inputs are not represented",
                            ));
                            continue;
                        };
                        let instance = self.normalize(t.subst(&impl_args));
                        let env = self.caller_region_goals();
                        if !self.constrain_family_outlives(instance, &row, b, &env, range) {
                            self.type_outlives(instance, b, range);
                        }
                    }
                    if handled {
                        continue;
                    }
                    let instance = self.normalize(t.subst(&impl_args));
                    if instance.has_error() || instance.has_infer() {
                        self.errors.push(Diagnostic::new(
                            range,
                            "impl type-outlives subject is not represented",
                        ));
                        continue;
                    }
                    if let TyKind::Param(p) = t.kind()
                        && let Some(vars) = type_vars.get(p.index as usize)
                    {
                        if matches!(instance.kind(), TyKind::Alias(alias)
                            if flux_ty::regions::has_projection_inputs(self.items, alias))
                        {
                            let env = self.caller_region_goals();
                            if self.constrain_family_outlives(instance, vars, b, &env, range) {
                                continue;
                            }
                        }
                        let components =
                            flux_ty::regions::outlives_type_components(items, sigs, instance);
                        // An ADT can hide a projected field even when none
                        // of its generic arguments is itself a projection.
                        if !matches!(instance.kind(), TyKind::Alias(_))
                            && vars.len() == self.slots(instance) as usize
                            && (instance.has_aliases()
                                || instance.has_opaques()
                                || components.iter().any(|&ty| {
                                    self.slots(ty) != 0 || self.slots(self.normalize(ty)) != 0
                                }))
                        {
                            self.stored_type_outlives(instance, vars, b, self.proving, range);
                            continue;
                        }
                        if !instance.has_aliases_or_opaques()
                            && let Some(bounds) = &mut self.param_set_type_outlives
                        {
                            bounds.extend(vars.iter().map(|&v| Outlives::Region(v, b)));
                            bounds.extend(components.iter().map(|&ty| Outlives::Type(ty, b)));
                        }
                        for &v in &vars.clone() {
                            self.outlives(v, b, self.proving, range);
                        }
                        self.type_outlives_components(components, b, range);
                        continue;
                    }
                    self.type_outlives(instance, b, range);
                }
            }
        }
        if !self.prove_projection_bounds(
            &regions.projection_bounds,
            &lifetimes,
            &impl_args,
            &type_vars,
            &selection_env,
            range,
        ) {
            self.errors.push(Diagnostic::new(
                range,
                "impl associated output outlives condition cannot be proved",
            ));
        }
        work.enqueue_impl(
            self, parent, goal, imp, lifetimes, impl_args, type_vars, range, depth,
        );
    }

    /// Proves what bound `p` of an item, with lifetimes `lifetimes`,
    /// generic arguments `args` and their slots `arg_vars`, says an
    /// associated type is (`I: Iterator<Item = &'a T>`), its slots
    /// `table`: the type the instance's normalizes to must be it,
    /// lifetimes and all.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prove_projection(
        &mut self,
        p: flux_ty::traits::Projection,
        table: &[Region],
        input: Option<&ProjectionInputRecipe>,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        range: TextRange,
    ) {
        if table.len() != flux_ty::regions::slots(self.items, p.ty) {
            self.errors.push(Diagnostic::new(
                range,
                "associated equality output metadata is incomplete",
            ));
            return;
        }
        let TyKind::Alias(alias) = Ty::alias(p.alias).subst(args).kind() else {
            return;
        };
        let actual_ty = self.normalize(Ty::alias(alias));
        let expected_ty = self.normalize(p.ty.subst(args));
        if !flux_solve::fn_regions::same_binders(self.items, actual_ty, expected_ty) {
            self.errors.push(Diagnostic::new(
                range,
                "associated function pointer binders do not match",
            ));
            return;
        }
        if table.is_empty() && self.slots(expected_ty) == 0 && p.alias.family_lifetimes == 0 {
            return;
        }
        if self.is_fn_output(p.alias) {
            if let Some(ProjectionInputRecipe {
                predicate,
                subject,
                traits: rows,
                ..
            }) = input
            {
                // Replay the complete original bound, not an erased alias
                // with fresh tuple slots. The proof keeps its input domain.
                let previous =
                    std::mem::replace(&mut self.call_projections, vec![(p, table.into())]);
                self.prove_bound(
                    *predicate, subject, rows, lifetimes, args, arg_vars, range, 0,
                );
                self.call_projections = previous;
            } else if self.slots(expected_ty) != 0 {
                self.errors.push(Diagnostic::new(
                    range,
                    "callable output input occurrence is not represented",
                ));
            }
            return;
        }
        let mut alias_vars = Vec::with_capacity(p.alias.args.len());
        let mut projection_late = None;
        let actual = if p.alias.family_args.is_empty() && p.alias.family_lifetimes == 0 {
            if let Some(recipe) = input {
                let Some(goal) =
                    self.projection_input_goal(alias, recipe, lifetimes, args, arg_vars)
                else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "associated equality input occurrence is not represented",
                    ));
                    return;
                };
                projection_late = Some(goal.bound);
                alias_vars = goal.vars;
                self.ordinary_projection_output(alias, &goal.lifetimes, &alias_vars)
            } else {
                // Parameter-only legacy projections carry their rows in the
                // generic arguments. Explicit references need source metadata.
                if p.alias.owner_lifetimes != 0
                    || p.alias.args.iter().any(|&ty| self.slots(ty) != 0)
                {
                    self.errors.push(Diagnostic::new(
                        range,
                        "associated equality input occurrence is not represented",
                    ));
                    return;
                }
                for &a in p.alias.args {
                    let Some(vars) = self.bound_slots(a, args, arg_vars) else {
                        return;
                    };
                    alias_vars.push(vars);
                }
                self.normalize_regions(alias, &alias_vars, 0)
            }
        } else if alias.family_lifetimes != 0
            && let Some(recipe) = input
        {
            let Some(goal) = self.projection_input_goal(alias, recipe, lifetimes, args, arg_vars)
            else {
                self.errors.push(Diagnostic::new(
                    range,
                    "associated equality input occurrence is not represented",
                ));
                return;
            };
            projection_late = Some(goal.bound.clone());
            let family = recipe
                .family
                .iter()
                .map(|&region| match region {
                    Region::Param(i) => lifetimes.get(i as usize).copied(),
                    Region::Late(i) => goal.bound.get(i as usize).copied(),
                    Region::Static => Some(STATIC),
                    Region::Erased => None,
                })
                .collect::<Option<Vec<_>>>();
            family.and_then(|family| self.family_output_for_bound(alias, &goal, &family))
        } else {
            for &a in p.alias.args {
                let Some(vars) = self.bound_slots(a, args, arg_vars) else {
                    return;
                };
                alias_vars.push(vars);
            }
            self.instantiate_sig(Ty::alias(p.alias), &[], &mut |_| None, args, arg_vars)
        };
        let Some(actual) = actual else {
            self.errors.push(Diagnostic::new(
                range,
                "associated equality input regions are not supported yet",
            ));
            return;
        };
        let previous_late = self.late_inputs.clone();
        self.late_inputs = projection_late.unwrap_or_else(|| {
            p.alias.args.get(1).map_or(Vec::new(), |&ty| {
                self.late_slots(
                    ty,
                    alias_vars.get(1).map_or(&[][..], Vec::as_slice),
                    args,
                    arg_vars,
                )
            })
        });
        let expected = self.bound_slots_in(p.ty, table, lifetimes, args, arg_vars);
        self.late_inputs = previous_late;
        let Some(expected) = expected else {
            self.errors.push(Diagnostic::new(
                range,
                "associated equality output regions are not represented",
            ));
            return;
        };
        if actual.len() != expected.len() {
            self.errors.push(Diagnostic::new(
                range,
                "associated family equality region rows do not match",
            ));
        }
        if actual.len() == expected.len() {
            for (a, b) in actual.into_iter().zip(expected) {
                self.equate(a, b, Category::CallArgument, range);
            }
        }
    }

    /// Materialize stored associated fields while the hidden value's rows are
    /// available. A bare associated type cannot recover its output lifetimes.
    pub(super) fn stored_type_outlives(
        &mut self,
        ty: Ty,
        vars: &[Var],
        bound: Var,
        category: Category,
        range: TextRange,
    ) {
        fn exposes_projection(ty: Ty, projected: &FxHashSet<flux_hir::StructId>) -> bool {
            match ty.kind() {
                TyKind::Alias(_) => true,
                TyKind::Adt(adt, _) if projected.contains(&adt.strukt) => true,
                TyKind::Closure(_, args) => {
                    exposes_projection(flux_ty::ClosureArgs::split(args).upvars, projected)
                }
                TyKind::FnDef(def) => def
                    .args
                    .iter()
                    .any(|&arg| exposes_projection(arg, projected)),
                TyKind::FnPtr(sig) => sig.regions.is_some_and(|regions| {
                    regions
                        .types
                        .iter()
                        .any(|&ty| exposes_projection(ty, projected))
                }),
                _ => ty
                    .children()
                    .any(|child| exposes_projection(child, projected)),
            }
        }

        let mut pending = vec![(ty, vars.to_vec(), Vec::<flux_hir::StructId>::new())];
        let mut seen = FxHashSet::default();
        let projected = flux_ty::regions::structs_with_projections(self.sigs);
        while let Some((ty, vars, mut active)) = pending.pop() {
            if !seen.insert((ty, vars.clone(), active.clone())) {
                continue;
            }
            if vars.len() != self.slots(ty) as usize {
                self.type_outlives(ty, bound, range);
                continue;
            }
            // Closed nominal types have no free regions to constrain. Their
            // field projections were checked against the type declaration.
            if vars.is_empty() && flux_ty::regions::is_closed_nominal(self.items, ty) {
                continue;
            }
            if let TyKind::Opaque(opaque) = ty.kind()
                && let Some(decl) = self
                    .sigs
                    .regions
                    .fns
                    .get(opaque.function)
                    .and_then(|f| f.opaques.get(opaque.index as usize))
                && let [declared] = *decl.outlives
                && let Some(region) = match declared {
                    Region::Static => Some(STATIC),
                    Region::Param(_) => decl
                        .captures
                        .iter()
                        .position(|&capture| capture == declared)
                        .and_then(|slot| vars.get(slot).copied()),
                    Region::Erased | Region::Late(_) => None,
                }
            {
                // The opaque's defining body proves this bound. Its generic
                // arguments can describe outputs without being stored.
                self.outlives(region, bound, category, range);
                continue;
            }
            if let TyKind::Adt(adt, args) = ty.kind()
                && flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine")
                && let Some(&capture) = args.first()
                && let Some(capture_row) = vars.get(..self.slots(capture) as usize)
            {
                pending.push((capture, capture_row.to_vec(), active));
                continue;
            }
            if matches!(ty.kind(), TyKind::Alias(alias) if flux_ty::regions::has_projection_inputs(self.items, alias))
            {
                let env = if self.body.owner.is_some() {
                    self.caller_region_goals()
                } else {
                    self.family_goals.clone()
                };
                if !self.constrain_family_outlives(ty, &vars, bound, &env, range) {
                    self.errors.push(Diagnostic::new(
                        range,
                        "associated output outlives inputs cannot be proved",
                    ));
                }
                continue;
            }
            if let TyKind::FnDef(def) = ty.kind() {
                let mut at = def.fixed_region_count();
                for arg in flux_ty::regions::function_item_type_args(self.items, def) {
                    let end = at + self.slots(arg) as usize;
                    pending.push((arg, vars[at..end].to_vec(), active.clone()));
                    at = end;
                }
                continue;
            }
            let (children, mut at): (Vec<Ty>, usize) = match ty.kind() {
                TyKind::Adt(adt, args) => (
                    args.iter()
                        .zip(&self.items.structs[adt.strukt].generics.params)
                        .filter_map(|(&arg, parameter)| (!parameter.is_const()).then_some(arg))
                        .collect(),
                    self.items.structs[adt.strukt].generics.lifetimes.len(),
                ),
                // Associated bindings can contain projections. Split their
                // selection rows before proving that the object type outlives
                // its destination.
                TyKind::Dynamic(object) => (
                    flux_ty::regions::object_region_types(self.items, object).collect(),
                    flux_ty::regions::object_own_slots(self.items, object),
                ),
                TyKind::Tuple(types) => (types.to_vec(), 0),
                TyKind::Ref(_, inner) => (vec![inner], 1),
                TyKind::RawPtr(_, inner) | TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                    (vec![inner], 0)
                }
                TyKind::Closure(_, args) => (vec![flux_ty::ClosureArgs::split(args).upvars], 0),
                TyKind::FnPtr(signature) => signature
                    .regions
                    .map_or((Vec::new(), 0), |r| (r.types.to_vec(), r.free as usize)),
                _ => {
                    for var in vars {
                        self.outlives(var, bound, category, range);
                    }
                    self.type_outlives(ty, bound, range);
                    continue;
                }
            };
            for &var in &vars[..at] {
                self.outlives(var, bound, category, range);
            }
            for child in children {
                let end = at + self.slots(child) as usize;
                let Some(row) = vars.get(at..end) else {
                    self.type_outlives(ty, bound, range);
                    break;
                };
                pending.push((child, row.to_vec(), active.clone()));
                at = end;
            }
            let TyKind::Adt(adt, _) = ty.kind() else {
                continue;
            };
            // Generic arguments remain obligations on recursive paths. Expanding
            // the same declaration's fields again would grow recursive containers.
            if active.contains(&adt.strukt) || !projected.contains(&adt.strukt) {
                continue;
            }
            active.push(adt.strukt);
            let variants = self
                .sigs
                .variant_starts
                .get(adt.strukt)
                .map_or(1, |v| v.len().saturating_sub(1));
            for variant in 0..variants {
                let Some(fields) = flux_solve::variant_fields(self.sigs, ty, variant as u32) else {
                    continue;
                };
                for (field, &field_ty) in fields.iter().enumerate() {
                    // The type and lifetime arguments already account for
                    // ordinary fields. Only paths to hidden projections can
                    // add obligations here.
                    if !exposes_projection(field_ty, projected) {
                        continue;
                    }
                    let (field_ty, field_vars) = self.represented_field_regions(
                        ty,
                        &vars,
                        Some(variant as u32),
                        field as u32,
                    );
                    if let Some(field_vars) = field_vars {
                        pending.push((field_ty, field_vars.to_vec(), active.clone()));
                    } else {
                        self.type_outlives(ty, bound, range);
                    }
                }
            }
        }
    }

    /// `T: b` for the parameters and associated types in `ty`.
    pub(super) fn type_outlives(&mut self, ty: Ty, b: Var, range: TextRange) {
        let pending = flux_ty::regions::outlives_type_components(self.items, self.sigs, ty);
        self.type_outlives_components(pending, b, range);
    }

    pub(super) fn type_outlives_components(
        &mut self,
        mut pending: Vec<Ty>,
        b: Var,
        range: TextRange,
    ) {
        let mut seen = Vec::new();
        while let Some(component) = pending.pop() {
            if seen.contains(&component) {
                continue;
            }
            seen.push(component);
            let normalized = self.normalize(component);
            // Only erase an abstract test when normalization introduces no
            // reference slots. Their regions need the projection's input map,
            // which a bare Ty does not contain.
            if normalized != component && flux_ty::regions::slots(self.items, normalized) == 0 {
                pending.extend(flux_ty::regions::outlives_type_components(
                    self.items, self.sigs, normalized,
                ));
            } else {
                self.type_tests.push((component, b, range));
            }
        }
    }

    /// A call of a closure (`Fn::call(&c, (x,))`, `FnMut::call_mut` or
    /// `FnOnce::call_once`) whose body requires `required`: its
    /// lifetimes, mapped to the call's.
    pub(super) fn closure_call(
        &mut self,
        required: &ClosureRequirements,
        args: &[Operand],
        dest: &Place,
        range: TextRange,
    ) {
        if !self.closure_parent_regions(required, range) {
            return;
        }
        let (Some(closure), Some(params)) = (args.first(), args.get(1)) else {
            return self.opaque_call(args, dest, range);
        };
        let (self_ty, self_vars) = self.operand_regions(closure);
        let closure_ty = match self_ty.kind() {
            TyKind::Ref(_, inner) => inner,
            _ => self_ty,
        };
        let closure_args = match closure_ty.kind() {
            TyKind::Closure(_, args) => Some(args),
            _ => None,
        };
        let (self_ref, upvars) = match self_ty.kind() {
            TyKind::Ref(..) => (
                self_vars.first().copied(),
                self_vars.get(1..).unwrap_or(&[]),
            ),
            _ => (None, &self_vars[..]),
        };
        let upvars = upvars.to_vec();
        let (_, arg_vars) = self.operand_regions(params);
        let (_, dest_vars) = self.place_regions(dest);
        let map = |e: Ext| match e {
            Ext::Static => Some(STATIC),
            Ext::Parent(_, k) => Some(1 + k),
            Ext::SelfRef => self_ref,
            Ext::Upvar(k) => upvars.get(k as usize).copied(),
            Ext::Arg(k) => arg_vars.get(k as usize).copied(),
            Ext::Ret(k) => dest_vars.get(k as usize).copied(),
        };
        let category = self.category_into(dest);
        if let Some(closure_args) = closure_args {
            self.closure_type_requirements(required, closure_args, false, map, range);
        } else if !required.type_outlives.is_empty() {
            self.errors.push(Diagnostic::new(
                range,
                "closure type arguments are not represented",
            ));
        }

        for &(a, b, _) in &required.outlives {
            let category = match b {
                Ext::Ret(_) => category,
                _ => Category::CallArgument,
            };
            if let (Some(a), Some(b)) = (map(a), map(b)) {
                self.outlives(a, b, category, range);
            }
        }
    }

    /// Whether `alias` is `<F as FnOnce<A>>::Output`.
    pub(super) fn is_fn_output(&self, alias: AliasTy) -> bool {
        flux_ty::fn_trait_kind(self.items, alias.trait_) == Some(flux_ty::ClosureKind::FnOnce)
            && alias.name.as_str() == "Output"
    }

    /// Whether `alias` is a concrete callable's `Output`.
    pub(super) fn is_callable_output(&self, alias: AliasTy) -> bool {
        matches!(
            alias.args[0].kind(),
            TyKind::Closure(..)
                | TyKind::FnDef(_)
                | TyKind::FnPtr(_)
                | TyKind::Opaque(_)
                | TyKind::Dynamic(_)
        ) && self.is_fn_output(alias)
    }

    /// Closure `id`, whose captures have slots `upvars` (unknown if
    /// `None`), meets a `Fn`-family bound whose parameters have slots
    /// `inputs` (`None` if they cannot be told): what its body requires
    /// of the lifetimes of its parameters and captures, as the bound
    /// says they are. Where the bound's own lifetimes (`F: Fn(&T)`, any
    /// lifetime at each call) would have to outlive, or be outlived by,
    /// anything else, the closure does not meet it, as in rustc. What
    /// it returns is related where its `Output` is normalized.
    pub(super) fn closure_goal(
        &mut self,
        id: flux_ty::ClosureId,
        args: flux_ty::GenericArgs,
        upvars: Option<&[Var]>,
        inputs: Option<&[Var]>,
        ret: Option<&[Var]>,
        range: TextRange,
    ) {
        let requirements = self.requirements;
        let Some(required) = requirements.get(&id) else {
            return;
        };
        if !self.closure_parent_regions(required, range) {
            return;
        }
        if required
            .type_outlives
            .iter()
            .any(|&(_, target, _)| match target {
                Ext::Arg(k) => inputs.and_then(|rows| rows.get(k as usize)).is_none(),
                Ext::Ret(k) => ret.is_some_and(|rows| rows.get(k as usize).is_none()),
                Ext::SelfRef => true,
                _ => false,
            })
        {
            self.errors.push(Diagnostic::new(
                range,
                "closure type-outlives input target is not represented",
            ));
            return;
        }
        self.proven_closures.insert(id);
        if ret.is_some() {
            self.output_closures.insert(id);
        }
        let slot = |cx: &Cx<'_>, e: Ext| match e {
            Ext::Static => ClosureSlot::Var(STATIC),
            Ext::Parent(_, k) => ClosureSlot::Var(1 + k),
            Ext::Upvar(k) => match upvars.and_then(|u| u.get(k as usize)) {
                Some(&v) => ClosureSlot::Var(v),
                None => ClosureSlot::None,
            },
            Ext::Arg(k) => match inputs.map(|i| i.get(k as usize)) {
                None => ClosureSlot::Input,
                Some(Some(&v)) if cx.holes.contains(&v) => ClosureSlot::HigherRanked(v),
                Some(Some(&v)) => ClosureSlot::Var(v),
                Some(None) => ClosureSlot::None,
            },
            // What the bound says it returns, where its result has the
            // bound's own lifetimes; else related where its `Output` is
            // normalized.
            Ext::Ret(k) => match ret.and_then(|r| r.get(k as usize)) {
                Some(&v) if cx.holes.contains(&v) => ClosureSlot::HigherRanked(v),
                Some(&v) => ClosureSlot::Var(v),
                None => ClosureSlot::Ret,
            },
            Ext::SelfRef => ClosureSlot::None,
        };
        self.closure_type_requirements(
            required,
            args,
            true,
            |e| match e {
                Ext::Static => Some(STATIC),
                Ext::Parent(_, k) => Some(1 + k),
                Ext::Upvar(k) => upvars.and_then(|vars| vars.get(k as usize)).copied(),
                Ext::Arg(k) => inputs.and_then(|vars| vars.get(k as usize)).copied(),
                Ext::Ret(k) => ret.and_then(|vars| vars.get(k as usize)).copied(),
                Ext::SelfRef => None,
            },
            range,
        );
        for &(a, b, at) in &required.outlives {
            match (slot(self, a), slot(self, b)) {
                // A membership-only Fn<Args> obligation has no Output
                // equality. Result relations are checked when Output is used.
                (ClosureSlot::Ret, _) | (_, ClosureSlot::Ret) => {}
                (ClosureSlot::HigherRanked(x), ClosureSlot::HigherRanked(y))
                    if x == y || self.hole_pairs.contains(&(x, y)) => {}
                (ClosureSlot::Var(STATIC), ClosureSlot::HigherRanked(_)) => {}
                // An input that already bounds this placeholder can supply
                // the result without also outliving the other input bounds.
                (ClosureSlot::Var(x), ClosureSlot::HigherRanked(y))
                    if self.hole_pairs.contains(&(x, y)) => {}
                // What must outlive a bound's own lifetime must outlive
                // every lifetime allowed by its input type: forever
                // unless the input's well-formedness bounds it.
                (ClosureSlot::Var(x), ClosureSlot::HigherRanked(y)) => {
                    // `&T` bounds the placeholder by the lifetimes in T:
                    // `Fn(&&'short U) -> &U` may return that inner
                    // reference without requiring it to be static.
                    let upper: Vec<_> = self
                        .hole_pairs
                        .iter()
                        .filter(|&&(a, b)| b == y && !self.holes.contains(&a))
                        .map(|&(a, _)| a)
                        .collect();
                    if upper.is_empty() {
                        self.outlives(x, STATIC, Category::ClosureBounds, range);
                    } else {
                        for u in upper {
                            self.outlives(x, u, Category::ClosureBounds, range);
                        }
                    }
                }
                (ClosureSlot::HigherRanked(_), _) | (_, ClosureSlot::HigherRanked(_)) => {
                    let message = match b {
                        Ext::Upvar(_) => "borrowed data escapes outside of closure",
                        _ => "lifetime may not live long enough",
                    };
                    let d = Diagnostic::new(at, message);
                    if !self.errors.contains(&d) {
                        self.errors.push(d);
                    }
                }
                (ClosureSlot::Var(x), ClosureSlot::Var(y)) => {
                    self.outlives(x, y, Category::CallArgument, range);
                }
                (ClosureSlot::Input, ClosureSlot::Var(y)) => {
                    for x in self.call_inputs.clone() {
                        self.outlives(x, y, Category::CallArgument, range);
                    }
                }
                (ClosureSlot::Var(x), ClosureSlot::Input) => {
                    for y in self.call_inputs.clone() {
                        self.outlives(x, y, Category::CallArgument, range);
                    }
                }
                _ => {}
            }
        }
    }

    /// The slots of what closure `id`, with generic arguments `list`,
    /// returns when its captures have slots `upvars` and its
    /// parameters `inputs`: new regions, which what its body returns
    /// of them outlives.
    pub(super) fn closure_output(
        &mut self,
        id: flux_ty::ClosureId,
        list: &'static [Ty],
        upvars: &[Var],
        inputs: &[Var],
    ) -> Vec<Var> {
        let ret = flux_ty::ClosureArgs::split(list).ret();
        let n = self.slots(ret);
        let outs = self.fresh_list(n);
        let range = self.call_range;
        let requirements = self.requirements;
        let Some(required) = requirements.get(&id) else {
            // A body not checked: it may return anything it is given.
            for &o in &outs {
                for &i in upvars.iter().chain(inputs) {
                    self.outlives(i, o, Category::CallArgument, range);
                }
            }
            return outs;
        };
        if !self.closure_parent_regions(required, range) {
            return outs;
        }
        self.output_closures.insert(id);
        let var = |e: Ext| match e {
            Ext::Static => Some(STATIC),
            Ext::Parent(_, k) => Some(1 + k),
            Ext::Upvar(k) => upvars.get(k as usize).copied(),
            Ext::Arg(k) => inputs.get(k as usize).copied(),
            Ext::Ret(k) => outs.get(k as usize).copied(),
            Ext::SelfRef => None,
        };
        self.closure_type_requirements(required, list, false, var, range);
        for &(a, b, _) in &required.outlives {
            if !matches!(a, Ext::Ret(_)) && !matches!(b, Ext::Ret(_)) {
                continue;
            }
            if let (Some(x), Some(y)) = (var(a), var(b)) {
                self.outlives(x, y, Category::CallArgument, range);
            }
        }
        outs
    }

    /// Named annotation lifetimes currently retain their enclosing signature
    /// identity. A different function needs a substitution table, never an
    /// accidental match by the same numeric lifetime-parameter index.
    pub(super) fn closure_parent_regions(
        &mut self,
        required: &ClosureRequirements,
        range: TextRange,
    ) -> bool {
        let supported = required.outlives.iter().all(|&(a, b, _)| {
            [a, b].iter().all(|e| match e {
                Ext::Parent(owner, _) => Some(*owner) == self.body.owner,
                _ => true,
            })
        });
        let supported = supported && required.type_outlives.iter().all(|&(_, target, _)| {
            !matches!(target, Ext::Parent(owner, _) if Some(owner) != self.body.owner)
        });
        if !supported {
            let error = Diagnostic::new(
                range,
                "named closure annotation lifetimes across function boundaries are not supported yet",
            );
            if !self.errors.contains(&error) {
                self.errors.push(error);
            }
        }
        supported
    }

    /// The closures in a value of type `ty` with slots `vars`: each one's
    /// id and its captures' slots, into `out`.
    pub(super) fn closures_in(
        &mut self,
        ty: Ty,
        vars: &[Var],
        next: &mut usize,
        out: &mut Vec<(flux_ty::ClosureId, flux_ty::GenericArgs, Vec<Var>)>,
    ) {
        match ty.kind() {
            TyKind::Ref(_, t) => {
                *next += 1;
                self.closures_in(t, vars, next, out);
            }
            TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
                self.closures_in(t, vars, next, out)
            }
            TyKind::Tuple(list) => {
                for &t in list {
                    self.closures_in(t, vars, next, out);
                }
            }
            TyKind::Adt(adt, _)
                if flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine") =>
            {
                // The closure is the future's private body, not a callback
                // independently passed to Pin or Future consumers. Its checked
                // output flows through the represented Future::Output type.
                *next += self.slots(ty) as usize;
            }
            TyKind::Adt(adt, list) => {
                *next += self.items.structs[adt.strukt].generics.lifetimes.len();
                for &t in list {
                    self.closures_in(t, vars, next, out);
                }
            }
            TyKind::Closure(id, args) => {
                let n = self.slots(ty) as usize;
                let own = vars.get(*next..*next + n).unwrap_or(&[]).to_vec();
                out.push((id, args, own));
                // Captured closures are private implementation details of this
                // callable. Its body summary composes their calls; treating
                // them as independent callee arguments invents result flows.
                *next += n;
            }
            TyKind::Opaque(_) => {
                // Its public bounds describe calls and result lifetimes.
                // Closures among the hidden implementation's type arguments
                // are not independently passed to a consumer of this value.
                *next += self.slots(ty) as usize;
            }
            // Nothing in it is a closure of its own, but it has slots.
            _ => *next += self.slots(ty) as usize,
        }
    }

    /// A closure, whose captures have slots `upvars`, passed to a call
    /// that may call it: what its body requires of what it captures.
    /// The callee's bounds say how it is called, which relates what it
    /// requires of its parameters and its result; where they did not,
    /// what it returns may hold anything the call is given, and what it
    /// keeps of its parameters, which flux cannot tell, is not
    /// supported where the callee's signature is unknown.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn passed_closure(
        &mut self,
        id: flux_ty::ClosureId,
        closure_args: flux_ty::GenericArgs,
        upvars: &[Var],
        args: &[Operand],
        dest: &Place,
        range: TextRange,
        signature_known: bool,
    ) {
        let Some(required) = self.requirements.get(&id) else {
            return;
        };
        self.closure_type_requirements(
            required,
            closure_args,
            true,
            |e| match e {
                Ext::Static => Some(STATIC),
                Ext::Parent(_, k) => Some(1 + k),
                Ext::Upvar(k) => upvars.get(k as usize).copied(),
                _ => None,
            },
            range,
        );
        let mut inputs = Vec::new();
        for op in args {
            inputs.extend(self.operand_regions(op).1);
        }
        let (_, dest_vars) = self.place_regions(dest);
        let category = self.category_into(dest);
        let proven = self.proven_closures.contains(&id);
        let output = self.output_closures.contains(&id);
        for &(_, target, at) in &required.type_outlives {
            let checked = match target {
                Ext::Arg(_) => proven,
                Ext::Ret(_) => output,
                Ext::SelfRef => false,
                _ => true,
            };
            if !checked {
                self.errors.push(Diagnostic::new(
                    at,
                    "closure type-outlives call target is not represented",
                ));
            }
        }
        for &(a, b, at) in &required.outlives {
            match (a, b) {
                (Ext::Arg(_), _) if proven => {}
                (Ext::Arg(_), _) if signature_known => {}
                (Ext::Arg(_), _) => {
                    let message =
                        "closures that keep references to their parameters are not supported yet";
                    let d = Diagnostic::new(at, message);
                    if !self.errors.contains(&d) {
                        self.errors.push(d);
                    }
                }
                // The declared signature and callable bounds carry the result
                // regions. Unknown signatures need conservative input flow.
                (_, Ext::Ret(_)) if signature_known || output => {}
                (_, Ext::Ret(_)) => {
                    for &d in &dest_vars {
                        for &i in &inputs {
                            self.outlives(i, d, category, range);
                        }
                    }
                }
                (Ext::Upvar(x), Ext::Upvar(y)) => {
                    if let (Some(&x), Some(&y)) = (upvars.get(x as usize), upvars.get(y as usize)) {
                        self.outlives(x, y, Category::CallArgument, range);
                    }
                }
                (Ext::Upvar(x), Ext::Static) => {
                    if let Some(&x) = upvars.get(x as usize) {
                        self.outlives(x, STATIC, Category::CallArgument, range);
                    }
                }
                _ => {}
            }
        }
    }
}
