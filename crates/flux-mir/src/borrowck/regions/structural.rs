//! Declaration proofs use stored component rows, never conservative fresh rows.
use super::*;

impl Cx<'_> {
    pub(super) fn structural_requirements(
        &self,
        goal: flux_ty::Predicate,
    ) -> Option<Vec<flux_ty::Predicate>> {
        if let Some(requirements) =
            flux_solve::traits::auto_trait_requirements(self.items, self.sigs, goal)
        {
            return Some(requirements);
        }
        if let TyKind::Closure(_, args) = goal.self_ty.kind()
            && let flux_solve::traits::ClosureGoal::Upvars(types) =
                flux_solve::traits::closure_goal(self.items, goal.trait_ref.trait_, args)
        {
            return Some(
                types
                    .iter()
                    .map(|&self_ty| flux_ty::Predicate {
                        self_ty,
                        trait_ref: goal.trait_ref,
                    })
                    .collect(),
            );
        }
        None
    }

    pub(super) fn prove_auto_super(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<bool> {
        let requirements = self.structural_requirements(goal.predicate)?;
        // A closed structural goal can use the same proof as a saved
        // coroutine witness when none of its edges depend on occurrence rows.
        let ty = goal.predicate.self_ty;
        if depth == 0
            && env.is_empty()
            && self.normalization.projections().is_empty()
            && flux_solve::traits::is_auto_trait(self.items, goal.predicate.trait_ref.trait_)
            && !ty.has_error()
            && !ty.has_infer()
            && !ty.has_params()
            && !ty.has_aliases()
            && !ty.has_opaques()
            && goal.lifetimes.is_empty()
            && goal.bound.is_empty()
            && goal.vars.iter().all(Vec::is_empty)
            && self.prove_auto_trait_without_rows(goal.predicate, &[])
        {
            return Some(true);
        }
        Some(
            self.auto_super_goals(goal, &requirements, env, depth)
                .is_some_and(|goals| {
                    goals
                        .iter()
                        .all(|next| self.impl_prove_super(next, env, depth + 1))
                }),
        )
    }

    fn auto_super_goals(
        &mut self,
        goal: &ImplRegionGoal,
        requirements: &[flux_ty::Predicate],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<Vec<ImplRegionGoal>> {
        if !goal.lifetimes.is_empty() || !goal.bound.is_empty() || goal.vars.len() != 1 {
            return None;
        }
        let ty = goal.predicate.self_ty;
        let row = &goal.vars[0];
        if row.len() != self.slots(ty) as usize {
            return None;
        }
        if requirements.is_empty() {
            return Some(Vec::new());
        }
        if let TyKind::Opaque(opaque) = ty.kind() {
            let hidden = *self.sigs.hidden.get(&(opaque.function, opaque.index))?;
            let mut offset = opaque.lifetimes as usize;
            let mut arguments = Vec::new();
            for &argument in opaque.args {
                let end = offset + self.slots(argument) as usize;
                arguments.push(row.get(offset..end)?.to_vec());
                offset = end;
            }
            if offset != row.len() {
                return None;
            }
            let actual = hidden.subst(opaque.args);
            let [requirement] = requirements else {
                return None;
            };
            if requirement.self_ty != actual {
                return None;
            }
            // Type arguments provide their own rows. If captured lifetimes
            // need a hidden placement recipe, prove only structural bounds
            // whose result is independent of that placement.
            let Some(output) =
                self.instantiate_sig(hidden, &[], &mut |_| None, opaque.args, &arguments)
            else {
                let predicates: Vec<_> = env.iter().map(|goal| goal.predicate).collect();
                return self
                    .prove_auto_trait_without_rows(*requirement, &predicates)
                    .then(Vec::new);
            };
            if output.len() != self.slots(actual) as usize {
                return None;
            }
            return Some(vec![ImplRegionGoal {
                predicate: *requirement,
                vars: vec![output],
                lifetimes: Vec::new(),
                bound: Vec::new(),
            }]);
        }
        if let TyKind::Adt(adt, args) = ty.kind() {
            let metadata = self.sigs.regions.structs.get(adt.strukt)?;
            let own = row.get(..metadata.lifetimes as usize)?;
            let mut at = own.len();
            let mut arg_rows = Vec::new();
            for &arg in args {
                let end = at + self.slots(arg) as usize;
                arg_rows.push(row.get(at..end)?.to_vec());
                at = end;
            }
            if at != row.len() {
                return None;
            }
            if flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine")
                && self.items.traits[goal.predicate.trait_ref.trait_]
                    .lang
                    .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            {
                let TyKind::Closure(id, closure_args) = args.first()?.kind() else {
                    return None;
                };
                let parts = flux_ty::ClosureArgs::split(closure_args);
                let stored = self.sigs.coroutine_witnesses.get(&id)?;
                if requirements.len() != stored.len() + 1 {
                    return None;
                }
                let predicates: Vec<_> = env.iter().map(|goal| goal.predicate).collect();
                let mut saved = Vec::new();
                for (&template, &requirement) in stored.iter().zip(requirements) {
                    if requirement.self_ty != template.subst(parts.parent) {
                        return None;
                    }
                    if self.prove_auto_trait_without_rows(requirement, &predicates) {
                        continue;
                    }
                    // Nothing records the regions of a saved type, so the proof
                    // has to hold for any, as in rustc: each place in the type
                    // gets a region of its own, with no relation to another.
                    let row = (0..self.slots(requirement.self_ty))
                        .map(|i| self.new_universal(format!("'saved{i}")))
                        .collect();
                    saved.push(ImplRegionGoal {
                        predicate: requirement,
                        vars: vec![row],
                        lifetimes: Vec::new(),
                        bound: Vec::new(),
                    });
                }
                // Captures do have occurrence rows: a closure's row is exactly
                // its capture tuple's row. Keep these for lifetime-sensitive impls.
                let captures = self.auto_component_goals(
                    &requirements[stored.len()..],
                    &[parts.upvars],
                    &arg_rows[..1],
                    env,
                    depth,
                )?;
                saved.extend(captures);
                return Some(saved);
            }
            if flux_solve::is_lang_struct(self.items, adt.strukt, "phantom_data") {
                return self.auto_component_goals(requirements, args, &arg_rows, env, depth);
            }
            let fields = self.sigs.structs.get(adt.strukt)?;
            if fields.len() != requirements.len() || fields.len() != metadata.fields.len() {
                return None;
            }
            let tables = metadata.fields.clone();
            let fields = fields.to_vec();
            let mut goals = Vec::new();
            for ((field, table), requirement) in
                fields.into_iter().zip(tables.iter()).zip(requirements)
            {
                let next = self.impl_region_goal_with_proof(
                    flux_ty::Predicate {
                        self_ty: field,
                        trait_ref: requirement.trait_ref,
                    },
                    table,
                    &TraitRefRegions::default(),
                    own,
                    args,
                    &arg_rows,
                    Some((env, depth + 1)),
                    false,
                )?;
                if next.predicate.self_ty != self.normalize(requirement.self_ty) {
                    return None;
                }
                goals.push(next);
            }
            return Some(goals);
        }
        let components: Vec<Ty> = match ty.kind() {
            TyKind::Tuple(types) => types.to_vec(),
            TyKind::Array(element, _) | TyKind::Slice(element) => vec![element],
            TyKind::Ref(_, inner) | TyKind::RawPtr(_, inner) => vec![inner],
            TyKind::Closure(_, args) => {
                let parts = flux_ty::ClosureArgs::split(args);
                if requirements.len() == 1 && requirements[0].self_ty == parts.upvars {
                    vec![parts.upvars]
                } else {
                    parts.upvar_types().to_vec()
                }
            }
            _ => return None,
        };
        let mut at = usize::from(matches!(ty.kind(), TyKind::Ref(..)));
        let mut rows = Vec::new();
        for &component in &components {
            let end = at + self.slots(component) as usize;
            rows.push(row.get(at..end)?.to_vec());
            at = end;
        }
        if at != row.len() {
            return None;
        }
        self.auto_component_goals(requirements, &components, &rows, env, depth)
    }

    fn prove_auto_trait_without_rows(
        &mut self,
        goal: flux_ty::Predicate,
        predicates: &[flux_ty::Predicate],
    ) -> bool {
        self.auto_trait_rows_independent(goal, &mut FxHashSet::default(), 0)
            && !self.requires_lifetime_proof(goal, &mut FxHashSet::default(), 0)
            && flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                predicates,
                self.normalization.projections(),
                &self.unsized_params,
            )
            .holds(goal, &mut Vec::new())
    }

    /// Structural decomposition can discard a reference's own lifetime.
    /// Selected impl headers can constrain it even without explicit bounds.
    fn auto_trait_rows_independent(
        &mut self,
        goal: flux_ty::Predicate,
        seen: &mut FxHashSet<flux_ty::Predicate>,
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        if !seen.insert(goal) {
            return true;
        }
        let opaque = match goal.self_ty.kind() {
            TyKind::Opaque(opaque) => Some(opaque),
            TyKind::Alias(alias)
                if !flux_ty::regions::has_declared_projection_inputs(alias)
                    && alias.args.len() == 1 =>
            {
                match alias.self_ty().kind() {
                    TyKind::Opaque(opaque) => Some(opaque),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(opaque) = opaque
            && goal.trait_ref.args.is_empty()
            && self.items.traits[goal.trait_ref.trait_]
                .lang
                .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            && self.opaque_bound_metadata(opaque)
            && flux_solve::traits::alias_bounds(self.sigs, &[], goal.self_ty).contains(&goal)
        {
            // A written opaque bound covers every occurrence of the opaque or
            // its ordinary associated output. Explicit projection inputs would
            // require occurrence rows to identify the same output.
            return true;
        }
        if let Some(requirements) = self.structural_requirements(goal) {
            return requirements
                .into_iter()
                .all(|requirement| self.auto_trait_rows_independent(requirement, seen, depth + 1));
        }
        if self.slots(goal.self_ty) == 0 {
            return true;
        }
        if let TyKind::Dynamic(object) = goal.self_ty.kind()
            && self.items.traits[goal.trait_ref.trait_]
                .lang
                .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
            && self
                .sigs
                .regions
                .traits
                .get(goal.trait_ref.trait_)
                .is_some_and(|regions| regions.names.is_empty() && regions.outlives.is_empty())
        {
            // An inherited marker is part of the object's declared contract.
            // Its membership does not depend on the object's lifetime slot.
            return flux_solve::traits::dyn_bounds(self.sigs, goal.self_ty, object).contains(&goal);
        }
        // A forwarding impl can carry regions through a type parameter.
        // A position with its own unrestricted lifetime parameter can
        // also accept any row. Check every prerequisite independently.
        if let Some((imp, arguments)) = self.matching_impl(goal) {
            return self.impl_rows_independent(imp, &arguments, seen, depth);
        }
        let TyKind::Alias(alias) = goal.self_ty.kind() else {
            return false;
        };
        flux_solve::traits::is_auto_trait(self.items, goal.trait_ref.trait_)
            && self
                .projection_output_without_rows(alias, seen, depth + 1)
                .is_some_and(|self_ty| {
                    self.auto_trait_rows_independent(
                        flux_ty::Predicate { self_ty, ..goal },
                        seen,
                        depth + 1,
                    )
                })
    }

    /// The output type of a saved projection is available without rows when
    /// its impl selection works for any placement of the input regions.
    fn projection_output_without_rows(
        &mut self,
        alias: flux_ty::AliasTy,
        seen: &mut FxHashSet<flux_ty::Predicate>,
        depth: u32,
    ) -> Option<Ty> {
        let trait_regions = self.sigs.regions.traits.get(alias.trait_)?;
        let declaration = self.sigs.traits.get(alias.trait_)?;
        if flux_ty::regions::has_declared_projection_inputs(alias)
            || alias.args.iter().any(|ty| ty.has_aliases())
            || !trait_regions.names.is_empty()
            || !trait_regions.outlives.is_empty()
            || trait_regions
                .families
                .iter()
                .any(|(name, family)| *name == alias.name && !family.outlives.is_empty())
            || declaration.families.iter().any(|(name, family)| {
                *name == alias.name
                    && (!family.predicates.is_empty() || !family.projections.is_empty())
            })
        {
            return None;
        }
        let (imp, arguments) = self.matching_impl(flux_solve::traits::alias_predicate(alias))?;
        let regions = self.sigs.regions.impls.get(imp)?;
        if regions
            .type_selections
            .iter()
            .any(|(name, selections)| *name == alias.name && !selections.is_empty())
            || regions.families.iter().any(|(name, family)| {
                *name == alias.name
                    && (!family.outlives.is_empty() || !family.selections.is_empty())
            })
            || !self.impl_rows_independent(imp, &arguments, seen, depth)
        {
            return None;
        }
        flux_solve::traits::instantiate_impl_type(self.sigs, imp, alias, &arguments)
    }

    fn impl_rows_independent(
        &mut self,
        imp: flux_hir::ImplId,
        arguments: &[Ty],
        seen: &mut FxHashSet<flux_ty::Predicate>,
        depth: u32,
    ) -> bool {
        let Some(regions) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        self.header_accepts_any_rows(imp, arguments)
            && regions.header_selections.iter().all(|row| row.is_empty())
            && regions.bounds.is_empty()
            && regions.projection_bounds.is_empty()
            && regions.bound_selfs.iter().all(|row| row.is_empty())
            && regions.bound_traits.iter().all(|bound| {
                bound.bound == 0
                    && bound.lifetimes.is_empty()
                    && bound.args.iter().all(|row| row.is_empty())
            })
            && self
                .sigs
                .impl_projections
                .get(imp)
                .is_none_or(|p| p.is_empty())
            && self.sigs.impl_predicates.get(imp).is_none_or(|predicates| {
                predicates.iter().all(|&predicate| {
                    self.auto_trait_rows_independent(predicate.subst(arguments), seen, depth + 1)
                })
            })
    }

    fn auto_component_goals(
        &mut self,
        requirements: &[flux_ty::Predicate],
        components: &[Ty],
        rows: &[Vec<Var>],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<Vec<ImplRegionGoal>> {
        if components.len() != requirements.len() || components.len() != rows.len() {
            return None;
        }
        let mut goals = Vec::new();
        for ((&component, row), requirement) in components.iter().zip(rows).zip(requirements) {
            // A changed projection needs its own occurrence input tables. ADT
            // fields use their declaration tables above; other containers may
            // carry an unchanged abstract header projection, but cannot invent
            // the output row of a newly selected family here.
            if component != requirement.self_ty || self.normalize(component) != component {
                return None;
            }
            let next = self.impl_region_goal_with_proof(
                flux_ty::Predicate {
                    self_ty: Ty::param(0, flux_intern::kw::SelfUpper),
                    trait_ref: requirement.trait_ref,
                },
                &[],
                &TraitRefRegions::default(),
                &[],
                &[component],
                std::slice::from_ref(row),
                Some((env, depth + 1)),
                false,
            )?;
            goals.push(next);
        }
        Some(goals)
    }

    pub(super) fn object_membership_outlives(&mut self, goal: &ImplRegionGoal) -> Option<()> {
        let declaration = self
            .sigs
            .regions
            .traits
            .get(goal.predicate.trait_ref.trait_)?;
        let requirements = declaration.outlives.clone();
        let args: Vec<_> = std::iter::once(goal.predicate.self_ty)
            .chain(goal.predicate.trait_ref.args.iter().copied())
            .collect();
        let map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(index) => goal.lifetimes.get(index as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        for requirement in requirements {
            match requirement {
                Outlives::Region(a, b) => {
                    self.outlives(map(a)?, map(b)?, Category::Boring, TextRange::default())
                }
                Outlives::Type(ty, end) => {
                    let end = map(end)?;
                    let rows = self.instantiate_sig(ty, &[], &mut { map }, &args, &goal.vars)?;
                    self.stored_type_outlives(
                        self.normalize(ty.subst(&args)),
                        &rows,
                        end,
                        Category::Boring,
                        TextRange::default(),
                    );
                }
            }
        }
        Some(())
    }

    pub(super) fn object_super_goals(
        &mut self,
        goal: &ImplRegionGoal,
    ) -> Option<Vec<ImplRegionGoal>> {
        let TyKind::Dynamic(object) = goal.predicate.self_ty.kind() else {
            return None;
        };
        if flux_ty::fn_trait_kind(self.items, object.trait_).is_some() {
            return None;
        }
        let row = goal.vars.first()?;
        if row.len() != self.slots(goal.predicate.self_ty) as usize {
            return None;
        }
        if let Some(signature) = object.quantified_signature() {
            let recipe = signature.regions?;
            let bound: Vec<_> = (0..recipe.bound).map(|_| self.fresh()).collect();
            let rows = self.quantified_object_rows(object, row.get(1..)?, &bound)?;
            let root = ImplRegionGoal {
                predicate: flux_solve::traits::dyn_principal(goal.predicate.self_ty, object),
                vars: std::iter::once(row.clone()).chain(rows.arguments).collect(),
                lifetimes: rows.owner,
                bound,
            };
            let mut goals = Vec::new();
            if !self.impl_super_goals(root, &mut goals, 0) {
                return None;
            }
            for &trait_ref in object.auto_traits {
                goals.push(ImplRegionGoal {
                    predicate: flux_ty::Predicate {
                        self_ty: goal.predicate.self_ty,
                        trait_ref,
                    },
                    vars: vec![row.clone()],
                    lifetimes: Vec::new(),
                    bound: Vec::new(),
                });
            }
            return Some(goals);
        }
        let own = flux_ty::regions::object_own_slots(self.items, object);
        let mut at = own;
        let mut args = Vec::new();
        for (index, ty) in flux_ty::regions::object_region_types(self.items, object).enumerate() {
            let end = at + self.slots(ty) as usize;
            let own = row.get(at..end)?.to_vec();
            if index < object.args.len() {
                args.push(own);
            }
            at = end;
        }
        if at != row.len() || args.len() != object.args.len() {
            return None;
        }
        let root = ImplRegionGoal {
            predicate: flux_solve::traits::dyn_principal(goal.predicate.self_ty, object),
            vars: std::iter::once(row.clone()).chain(args).collect(),
            lifetimes: row.get(1..own)?.to_vec(),
            bound: Vec::new(),
        };
        let mut goals = Vec::new();
        if !self.impl_super_goals(root, &mut goals, 0) {
            return None;
        }
        for &trait_ref in object.auto_traits {
            let marker = ImplRegionGoal {
                predicate: flux_ty::Predicate {
                    self_ty: goal.predicate.self_ty,
                    trait_ref,
                },
                vars: vec![row.clone()],
                lifetimes: Vec::new(),
                bound: Vec::new(),
            };
            if !self.impl_super_goals(marker, &mut goals, 0) {
                return None;
            }
        }
        Some(goals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof(source: &str) -> Option<bool> {
        let (_, _, hir) = flux_hir::lower_text("structural_proof.rs", source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, diagnostics) = flux_ty::signatures_checked(&hir.items, true, None);
        assert!(
            diagnostics.iter().all(|d| matches!(
                d.message.as_str(),
                "lifetime specialization and bounds in auto trait impls are not supported yet"
                    | "lifetime bound not satisfied"
            )),
            "{diagnostics:?}"
        );
        let imp = hir
            .items
            .impls
            .iter()
            .find(|(id, _)| {
                sigs.impl_traits
                    .get(*id)
                    .is_some_and(|t| t.name.as_str() == "Pass")
            })
            .unwrap()
            .0;
        impl_supertraits_match(&hir.items, &sigs, imp)
    }

    #[test]
    fn selected_static_impl_keeps_distinct_borrowed_field_rows() {
        for (bounds, expected) in [
            ("'a:'static,'b:'static", true),
            ("'a:'static,'b", false),
            ("'a,'b:'static", false),
        ] {
            let source = format!(
                "struct Guard<'a>(&'a u32);unsafe impl Send for Guard<'static>{{}}struct W<'a,'b>(Guard<'a>,Guard<'b>);trait Pass:Send{{}}impl<{bounds}>Pass for W<'a,'b>{{}}fn main(){{}}"
            );
            // This proof is tested below the unchanged public lifetime-marker
            // admission boundary. Both identical erased field types must retain
            // their own row when selecting the static-only implementation.
            assert_eq!(proof(&source), Some(expected), "{bounds}");
        }
    }

    #[test]
    fn recursive_static_impl_keeps_swapped_occurrence_rows() {
        for (bounds, expected) in [
            ("'a:'static,'b:'static", true),
            ("'a:'static,'b", false),
            ("'a,'b:'static", false),
        ] {
            let source = format!(
                "struct Guard<'a>(&'a u32);unsafe impl Send for Guard<'static>{{}}struct Node<'a,'b>{{value:Guard<'a>,other:&'b u32,next:Option<Box<Node<'b,'a>>>}}trait Pass:Send{{}}impl<{bounds}>Pass for Node<'a,'b>{{}}fn main(){{}}"
            );
            assert_eq!(proof(&source), Some(expected), "{bounds}");
        }
    }

    #[test]
    fn object_membership_does_not_assume_argument_outlives() {
        for (bound, expected) in [("", false), (":'static", true)] {
            let source = format!(
                "trait Foo<T>:std::any::Any{{}}trait Pass<T>:Foo<T>{{}}impl<'a{bound}>Pass<&'a str>for dyn Foo<&'a str>{{}}fn main(){{}}"
            );
            assert_eq!(proof(&source), Some(expected), "{bound}");
        }
    }
    #[test]
    fn object_principal_arguments_keep_independent_rows() {
        let (_, _, hir) = flux_hir::lower_text("object_rows.rs", "trait Get<A,B>{}fn main(){}");
        let (sigs, diagnostics) = flux_ty::signatures_checked(&hir.items, true, None);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let (trait_, data) = hir
            .items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Get")
            .unwrap();
        let args = Ty::list(&[
            Ty::new(TyKind::Ref(Mutability::Not, Ty::int(flux_ty::IntTy::U32))),
            Ty::new(TyKind::Ref(Mutability::Not, Ty::int(flux_ty::IntTy::U8))),
        ]);
        let object = flux_ty::DynTy {
            quantified: None,
            callable: None,
            trait_,
            name: data.name,
            args,
            auto_traits: &[],
            assoc_traits: &[],
            assoc_names: &[],
            assoc_tys: &[],
        };
        let body = Body::empty(None);
        let none = Requirements::default();
        for (first_static, second_static, expected) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
            (false, false, false),
        ] {
            let mut cx = Cx::new(&body, &hir.items, &sigs, &none);
            assert_eq!(cx.new_universal("'static".into()), STATIC);
            let a = cx.new_universal("'a".into());
            let b = cx.new_universal("'b".into());
            if first_static {
                cx.known_pairs.push((a, STATIC));
            }
            if second_static {
                cx.known_pairs.push((b, STATIC));
            }
            let goal = ImplRegionGoal {
                predicate: flux_solve::traits::dyn_principal(
                    Ty::new(TyKind::Dynamic(object)),
                    object,
                ),
                vars: vec![vec![STATIC, a, b], vec![STATIC], vec![STATIC]],
                lifetimes: Vec::new(),
                bound: Vec::new(),
            };
            assert!(cx.impl_prove_super(&goal, &[], 0));
            cx.close_known();
            let solution = cx.solve(&Points::new(&body), &[], &[]);
            assert_eq!(
                cx.check_universal(&solution).is_empty(),
                expected,
                "a_static={first_static}, b_static={second_static}"
            );
        }
    }
}
