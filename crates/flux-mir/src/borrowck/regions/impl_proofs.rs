//! Impl header alias verification and declaration supertrait proofs.

use super::*;

impl<'a> Cx<'a> {
    /// Concrete associated-type normalization may itself select an impl
    /// with region-dependent bounds. Until that selection can be proved here,
    /// only projections guaranteed by the header's own bounds are available.
    pub(super) fn impl_aliases_known(&self, ty: Ty, args: &[Ty]) -> bool {
        self.impl_aliases_known_from(ty, args, None)
    }

    pub(super) fn impl_aliases_known_from(
        &self,
        ty: Ty,
        args: &[Ty],
        owner: Option<flux_ty::Predicate>,
    ) -> bool {
        let ty = if args.is_empty() { ty } else { ty.subst(args) };
        if let TyKind::Alias(alias) = ty.kind()
            && !self
                .normalization
                .projections()
                .iter()
                .any(|p| p.alias == alias)
            && !self.header_aliases.contains(&alias)
            && !(owner == Some(flux_solve::traits::alias_predicate(alias))
                && !flux_ty::regions::has_declared_projection_inputs(alias)
                && alias
                    .args
                    .iter()
                    .all(|&ty| flux_ty::regions::slots(self.items, ty) == 0))
            && !(self.items.traits[alias.trait_]
                .generics
                .lifetimes
                .is_empty()
                && alias
                    .args
                    .iter()
                    .all(|&arg| flux_ty::regions::slots(self.items, arg) == 0)
                && self
                    .normalization
                    .memberships()
                    .contains(&flux_ty::Predicate {
                        self_ty: alias.args[0],
                        trait_ref: flux_ty::TraitRef {
                            trait_: alias.trait_,
                            name: alias.trait_name,
                            args: &alias.args[1..],
                        },
                    }))
        {
            return false;
        }
        ty.children()
            .all(|t| self.impl_aliases_known_from(t, &[], owner))
    }

    /// Prove nested, region-free selections before using their normalized RHS.
    /// Region-bearing projections still need their occurrence tables.
    pub(super) fn impl_aliases_proven(
        &mut self,
        ty: Ty,
        args: &[Ty],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT {
            return false;
        }
        let ty = if args.is_empty() { ty } else { ty.subst(args) };
        if self.impl_aliases_known(ty, &[]) {
            return true;
        }
        for child in ty.children() {
            if !self.impl_aliases_proven(child, &[], env, depth + 1) {
                return false;
            }
        }
        let TyKind::Alias(alias) = ty.kind() else {
            return true;
        };
        if flux_ty::regions::has_projection_inputs(self.items, alias)
            || !self.items.traits[alias.trait_]
                .generics
                .lifetimes
                .is_empty()
            || alias.args.iter().any(|&arg| self.slots(arg) != 0)
            || self.slots(self.normalize(ty)) != 0
        {
            return false;
        }
        // Child selections were proved above. Match the outer impl against
        // their normalized types, retaining the original proof obligations.
        let predicate = flux_ty::Predicate {
            self_ty: self.normalize(alias.args[0]),
            trait_ref: flux_ty::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: Ty::list(
                    &alias.args[1..]
                        .iter()
                        .map(|&ty| self.normalize(ty))
                        .collect::<Vec<_>>(),
                ),
            },
        };
        let goal = ImplRegionGoal {
            lifetimes: Vec::new(),
            predicate,
            vars: vec![Vec::new(); alias.args.len()],
            bound: Vec::new(),
        };
        if !self.impl_prove_super(&goal, env, 0) {
            return false;
        }
        if self.normalize(ty) == ty
            && env.iter().any(|known| {
                known.predicate == predicate
                    && known.lifetimes.is_empty()
                    && known.vars.iter().all(Vec::is_empty)
            })
        {
            // An original membership owns this abstract output. No selected
            // concrete RHS exists whose prerequisites need to be invented.
            return true;
        }
        if self.declared_region_free_bound(&goal, env) {
            // A header's abstract output supplies membership and its declared
            // equalities; there is no concrete impl RHS to select here.
            return true;
        }
        let Some((imp, impl_args)) =
            flux_solve::traits::select_impl(self.items, self.sigs, predicate)
        else {
            return false;
        };
        let Some(value) = flux_solve::traits::impl_type(self.sigs, imp, alias.name) else {
            return false;
        };
        self.impl_aliases_proven(value, &impl_args, env, depth + 1)
    }

    /// An unchanged abstract projection stores its captured input row. Keep
    /// that representation through a substituted container, while refusing to
    /// reinterpret a selected concrete output's fields as projection inputs.
    pub(super) fn represented_value_aliases_proven(
        &mut self,
        ty: Ty,
        row: &[Var],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT
            || row.len() != self.slots(ty) as usize
            || self.normalize(ty) != ty
        {
            return false;
        }
        if !ty.has_aliases() {
            return true;
        }
        if let TyKind::Alias(alias) = ty.kind() {
            return self
                .proven_family_output(alias, row, env, depth + 1)
                .is_some();
        }
        let (prefix, children): (usize, Vec<Ty>) = match ty.kind() {
            TyKind::Tuple(types) => (0, types.to_vec()),
            TyKind::Adt(adt, args) => (
                self.items.structs[adt.strukt].generics.lifetimes.len(),
                args.to_vec(),
            ),
            TyKind::Ref(_, inner) => (1, vec![inner]),
            TyKind::RawPtr(_, inner) | TyKind::Array(inner, _) | TyKind::Slice(inner) => {
                (0, vec![inner])
            }
            TyKind::Dynamic(object) => (
                flux_ty::regions::object_own_slots(self.items, object),
                flux_ty::regions::object_region_types(self.items, object).collect(),
            ),
            TyKind::Closure(_, args) => (0, vec![flux_ty::ClosureArgs::split(args).upvars]),
            TyKind::Opaque(opaque) => (opaque.lifetimes as usize, opaque.args.to_vec()),
            _ => return false,
        };
        let mut offset = prefix;
        for child in children {
            let end = offset + self.slots(child) as usize;
            let Some(child_row) = row.get(offset..end) else {
                return false;
            };
            if !self.represented_value_aliases_proven(child, child_row, env, depth + 1) {
                return false;
            }
            offset = end;
        }
        offset == row.len()
    }

    /// Prove legacy projection selections using only represented generic
    /// argument rows. No owner/family lifetime table is invented for an alias.
    pub(super) fn instantiated_aliases_proven(
        &mut self,
        ty: Ty,
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT {
            return false;
        }
        if self.impl_aliases_known(ty, args) {
            return true;
        }
        // A substituted parameter supplies only its value's output row. It
        // cannot also supply the original inputs of a hidden projection.
        if let TyKind::Param(parameter) = ty.kind() {
            if self.impl_aliases_proven(ty, args, env, depth) {
                return true;
            }
            let instance = ty.subst(args);
            // An original bound on this exact value occurrence already
            // establishes its formation. Reuse that value's output row, not
            // an invented set of inputs for its hidden projection.
            if let Some(row) = arg_vars.get(parameter.index as usize)
                && env.iter().any(|known| {
                    known.predicate.self_ty == self.normalize(instance)
                        && known.vars.first() == Some(row)
                })
            {
                return true;
            }
            if let Some(row) = arg_vars.get(parameter.index as usize)
                && self.represented_value_aliases_proven(instance, row, env, depth + 1)
            {
                return true;
            }
            // A logical abstract output can itself be passed as a type
            // argument. Its selection inputs must still be reconstructible;
            // its supplied output row is not reused as an input row.
            return instance != ty
                && self.instantiated_aliases_proven(instance, &[], &[], env, depth + 1);
        }
        for child in ty.children() {
            if !self.instantiated_aliases_proven(child, args, arg_vars, env, depth + 1) {
                return false;
            }
        }
        let TyKind::Alias(template) = ty.kind() else {
            return true;
        };
        if flux_ty::regions::has_projection_inputs(self.items, template)
            || !self.items.traits[template.trait_]
                .generics
                .lifetimes
                .is_empty()
        {
            return false;
        }
        let mut inputs = Vec::new();
        let mut rows = Vec::new();
        for &input in template.args {
            // A Param obtains its complete existing row from arg_vars. A
            // written reference/ADT lifetime without a selection table fails.
            let Some(row) = self.instantiate_sig(input, &[], &mut |_| None, args, arg_vars) else {
                return false;
            };
            let input = self.normalize(if args.is_empty() {
                input
            } else {
                input.subst(args)
            });
            if row.len() != self.slots(input) as usize {
                return false;
            }
            inputs.push(input);
            rows.push(row);
        }
        let predicate = flux_ty::Predicate {
            self_ty: inputs[0],
            trait_ref: flux_ty::TraitRef {
                trait_: template.trait_,
                name: template.trait_name,
                args: Ty::list(&inputs[1..]),
            },
        };
        let goal = ImplRegionGoal {
            predicate,
            lifetimes: Vec::new(),
            vars: rows.clone(),
            bound: Vec::new(),
        };
        if !self.impl_prove_super(&goal, env, depth + 1) {
            return false;
        }
        let projection = Ty::alias(AliasTy {
            args: Ty::list(&inputs),
            ..template
        });
        if let TyKind::Dynamic(object) = predicate.self_ty.kind()
            && let Some(declared) = flux_solve::traits::dyn_projections(
                self.items,
                self.sigs,
                predicate.self_ty,
                object,
            )
            .into_iter()
            .find(|declared| Ty::alias(declared.alias) == projection)
        {
            // The full principal/argument rows were proved above. An object's
            // declared equality selects no concrete impl; any further RHS
            // selection must still be independently represented and proved.
            return self.instantiated_aliases_proven(declared.ty, &[], &[], env, depth + 1);
        }
        // Membership from an original caller assumption justifies a
        // still-abstract output. It does not choose a candidate impl's RHS
        // or supply any outlives bound on that output.
        if self.normalize(projection) == projection
            && env.iter().any(|known| {
                known.predicate == goal.predicate
                    && known.lifetimes.len() == goal.lifetimes.len()
                    && known.vars.len() == goal.vars.len()
                    && known
                        .vars
                        .iter()
                        .zip(&goal.vars)
                        .all(|(a, b)| a.len() == b.len())
            })
        {
            return true;
        }
        if let TyKind::Alias(owner) = predicate.self_ty.kind()
            && owner.family_lifetimes == 0
            && owner.family_args.is_empty()
            && let Some(equality) = flux_solve::traits::alias_projections(self.sigs, owner)
                .into_iter()
                .find(|equality| Ty::alias(equality.alias) == projection)
            && let TyKind::Alias(sibling) = equality.ty.kind()
            && sibling.trait_ == owner.trait_
            && sibling.args == owner.args
            && sibling.owner_lifetimes == owner.owner_lifetimes
            && sibling.family_lifetimes == 0
            && sibling.family_args.is_empty()
            && let Some(row) = rows.first()
            && (self.normalize(equality.ty) == equality.ty
                || (row.is_empty()
                    && self.env_regions.iter().any(|(alias, _)| *alias == sibling)
                    && self.normalize(projection) == self.normalize(equality.ty)))
            && self
                .proven_family_output(owner, row, env, depth + 1)
                .is_some()
            && self
                .proven_family_output(sibling, row, env, depth + 1)
                .is_some()
        {
            // A declared equality can forward another output of the same
            // owner. Both selections use the original inputs. An equality
            // in the environment can supply the sibling's region row when
            // the owner has no lifetime inputs to distinguish occurrences.
            return true;
        }
        let Some((imp, impl_args)) = self.matching_impl(predicate) else {
            return false;
        };
        // An assumption proves membership, not the extra conditions of a
        // concrete impl chosen for normalization. Prove that selected path
        // without using the required trait itself as its own assumption.
        if env.iter().any(|known| known.predicate == goal.predicate) {
            let selected_env: Vec<_> = env
                .iter()
                .filter(|known| known.predicate != goal.predicate)
                .cloned()
                .collect();
            if !self.impl_prove_super(&goal, &selected_env, depth + 1) {
                return false;
            }
        }
        let Some(value) = flux_solve::traits::impl_type(self.sigs, imp, template.name) else {
            return false;
        };
        if self.impl_aliases_known(value, &impl_args)
            || self.impl_aliases_proven(value, &impl_args, env, depth + 1)
        {
            return true;
        }
        let Some(binding) = self.bind_impl(
            imp,
            &impl_args,
            &inputs,
            &rows,
            &[],
            TextRange::default(),
            depth + 1,
            None,
        ) else {
            return false;
        };
        // An unbound impl parameter cannot acquire an output row from the
        // type system's erased selection. Every row must come from its header.
        let Some(type_vars) = binding.types.into_iter().collect::<Option<Vec<_>>>() else {
            return false;
        };
        let Some(lifetimes) = binding.lifetimes.into_iter().collect::<Option<Vec<_>>>() else {
            return false;
        };
        let Some(block) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        let selections = block
            .type_selections
            .iter()
            .find(|(name, _)| *name == template.name)
            .map_or(&[][..], |(_, selections)| selections.as_ref());
        self.associated_value_selections_with_args(
            value,
            block
                .types
                .iter()
                .find(|(name, _)| *name == template.name)
                .map(|(_, table)| table.as_ref()),
            selections,
            &lifetimes,
            &impl_args,
            &type_vars,
            env,
            &mut FxHashMap::default(),
            false,
            depth + 1,
        )
    }

    /// Instantiate an impl bound without inventing lifetimes for missing
    /// metadata. An unrepresentable obligation must fail this universal check.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn impl_region_goal(
        &mut self,
        p: flux_ty::Predicate,
        table: &[Region],
        trait_regions: &TraitRefRegions,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
    ) -> Option<ImplRegionGoal> {
        self.impl_region_goal_with_proof(
            p,
            table,
            trait_regions,
            lifetimes,
            args,
            arg_vars,
            None,
            false,
        )
    }

    /// Selected impl predicates may normalize nested, region-free projections
    /// only after their selection requirements have been discharged.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn impl_region_goal_with_proof(
        &mut self,
        p: flux_ty::Predicate,
        table: &[Region],
        trait_regions: &TraitRefRegions,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        proof: Option<(&[ImplRegionGoal], u32)>,
        known_self: bool,
    ) -> Option<ImplRegionGoal> {
        self.impl_region_goal_with_inputs(
            p,
            table,
            trait_regions,
            lifetimes,
            args,
            arg_vars,
            proof,
            known_self,
            proof.map(|(environment, _)| environment),
            None,
        )
    }

    /// Original caller bounds and complete argument rows can prove nested
    /// selections. Written inputs without occurrence tables stay unsupported.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn impl_region_goal_with_inputs(
        &mut self,
        p: flux_ty::Predicate,
        table: &[Region],
        trait_regions: &TraitRefRegions,
        lifetimes: &[Var],
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        proof: Option<(&[ImplRegionGoal], u32)>,
        known_self: bool,
        projection_inputs: Option<&[ImplRegionGoal]>,
        projection_owner: Option<flux_ty::Predicate>,
    ) -> Option<ImplRegionGoal> {
        if trait_regions.lifetimes.len()
            != self.items.traits[p.trait_ref.trait_]
                .generics
                .lifetimes
                .len()
        {
            return None;
        }
        let callable = is_call_trait(self.items, p.trait_ref.trait_);
        let mut named_bound = FxHashMap::default();
        let mut bound = Vec::new();
        for index in 0..trait_regions.bound {
            let var = self.new_universal(format!("'bound{index}"));
            named_bound.insert(index, var);
            bound.push(var);
        }
        for &region in table
            .iter()
            .chain(trait_regions.lifetimes.iter())
            .chain(trait_regions.args.iter().flat_map(|row| row.iter()))
        {
            if let Region::Late(index) = region {
                if trait_regions.bound != 0 && index >= trait_regions.bound {
                    return None;
                }
                if trait_regions.bound == 0 && !callable {
                    return None;
                }
                let var = *named_bound
                    .entry(index)
                    .or_insert_with(|| self.new_universal(format!("'bound{index}")));
                if !bound.contains(&var) {
                    bound.push(var);
                }
            }
        }
        if !bound.is_empty() {
            self.close_known();
        }
        let trait_lifetimes = trait_regions
            .lifetimes
            .iter()
            .map(|&region| match region {
                Region::Static => Some(STATIC),
                Region::Param(i) => lifetimes.get(i as usize).copied(),
                Region::Late(i) => named_bound.get(&i).copied(),
                Region::Erased => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let self_input_table = table;
        let mut vars = Vec::new();
        let mut types = Vec::new();
        for (k, &ty) in std::iter::once(&p.self_ty)
            .chain(p.trait_ref.args)
            .enumerate()
        {
            let table = if k == 0 {
                table
            } else {
                trait_regions.args.get(k - 1).map_or(&[][..], |t| t)
            };
            // Supertraits and default arguments can repeat an already
            // represented Self. Reuse it only with the same original table,
            // or the same substituted type and complete argument row.
            let same_self = (ty == p.self_ty && table == self_input_table)
                || matches!(ty.kind(), TyKind::Param(param)
                    if args.get(param.index as usize).copied() == Some(p.self_ty.subst(args))
                        && arg_vars.get(param.index as usize).is_some_and(|row| vars.first() == Some(row)));
            let represented_self = known_self && (k == 0 || same_self);
            let mut aliases_proven = represented_self
                || self.impl_aliases_known_from(ty, args, projection_owner)
                || proof.is_some_and(|(env, depth)| self.impl_aliases_proven(ty, args, env, depth))
                || projection_inputs.is_some_and(|env| {
                    self.instantiated_aliases_proven(ty, args, arg_vars, env, 0)
                });
            if !aliases_proven && projection_inputs.is_none() {
                return None;
            }
            // Erased regions in the tuple of a parenthesized Fn bound are
            // that bound's fresh input lifetimes, not missing header lifetimes.
            // Generic arguments contribute their existing slots unchanged.
            let fresh: Vec<_> = if callable && k == 1 {
                table
                    .iter()
                    .filter(|&&r| r == Region::Erased)
                    .map(|_| self.new_universal("'callback".into()))
                    .collect()
            } else {
                Vec::new()
            };
            // Instantiating an associated input can compare caller bounds.
            // Its relation table must include the new callback placeholders.
            if !fresh.is_empty() {
                self.close_known();
            }
            bound.extend(fresh.iter().copied());
            let mut fresh = fresh.into_iter();
            let mut map = |r| match r {
                Region::Static => Some(STATIC),
                Region::Param(i) => lifetimes.get(i as usize).copied(),
                Region::Late(i) => named_bound.get(&i).copied(),
                Region::Erased => fresh.next(),
            };
            if !aliases_proven && let Some(env) = projection_inputs {
                aliases_proven =
                    self.written_aliases_proven(ty, table, &mut map, args, arg_vars, env, 0);
            }
            let slots = self.instantiate_sig(ty, table, &mut map, args, arg_vars)?;
            // Proving a selected occurrence may resolve this associated type.
            let original = if args.is_empty() { ty } else { ty.subst(args) };
            let instance = self.normalize(original);
            if slots.len() != self.slots(instance) as usize {
                return None;
            }
            // Written projection arguments carry occurrence rows too. Prove
            // their owners after instantiating that row, rather than inventing
            // inputs from their erased type or from generic arguments alone.
            if !aliases_proven
                && !projection_inputs.is_some_and(|env| {
                    self.represented_value_aliases_proven(original, &slots, env, 0)
                })
            {
                return None;
            }
            types.push(instance);
            vars.push(slots);
        }
        Some(ImplRegionGoal {
            lifetimes: trait_lifetimes,
            predicate: flux_ty::Predicate {
                self_ty: types[0],
                trait_ref: flux_ty::TraitRef {
                    args: Ty::list(&types[1..]),
                    ..p.trait_ref
                },
            },
            vars,
            bound,
        })
    }

    /// Trait parameters carry their declaration's prerequisites at every
    /// occurrence. A root membership is not evidence for those requirements.
    pub(super) fn trait_parameters_hold(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<bool> {
        let id = goal.predicate.trait_ref.trait_;
        let predicates = self.sigs.trait_predicates.get(id).map_or(&[][..], |p| p);
        if predicates.is_empty() {
            return Some(true);
        }
        let args: Vec<_> = std::iter::once(goal.predicate.self_ty)
            .chain(goal.predicate.trait_ref.args.iter().copied())
            .collect();
        let required = self.lifetime_trait_parameters(goal.predicate, depth);
        if required.is_empty() {
            return Some(true);
        }
        let (rows, bounds, _) = flux_ty::regions::trait_bound_regions(self.items, self.sigs, id)?;
        if rows.len() != predicates.len() || bounds.len() != predicates.len() {
            return None;
        }
        for index in required {
            let required = self.impl_region_goal_with_proof(
                predicates[index],
                &rows[index],
                &bounds[index],
                &goal.lifetimes,
                &args,
                &goal.vars,
                Some((env, depth)),
                false,
            )?;
            if !self.impl_prove_super(&required, env, depth + 1) {
                return Some(false);
            }
        }
        Some(true)
    }

    /// Only declaration prerequisites that select lifetime conditions need
    /// this region proof. Ordinary type-only bounds use the type solver.
    pub(super) fn lifetime_trait_parameters(
        &self,
        goal: flux_ty::Predicate,
        depth: u32,
    ) -> Vec<usize> {
        let args: Vec<_> = std::iter::once(goal.self_ty)
            .chain(goal.trait_ref.args.iter().copied())
            .collect();
        self.sigs
            .trait_predicates
            .get(goal.trait_ref.trait_)
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, &predicate)| {
                self.requires_lifetime_proof(
                    predicate.subst(&args),
                    &mut FxHashSet::default(),
                    depth,
                )
                .then_some(index)
            })
            .collect()
    }

    /// Elaborate while retaining the slots contributed by Self and generic
    /// arguments. Written reference lifetimes in supertrait arguments do not
    /// yet have tables; reject that boundary instead of guessing their regions.
    pub(super) fn impl_super_goals(
        &mut self,
        goal: ImplRegionGoal,
        out: &mut Vec<ImplRegionGoal>,
        depth: u32,
    ) -> bool {
        self.impl_super_goals_with_inputs(goal, out, depth, None)
    }

    /// Required declaration bounds may select projections using the original
    /// header environment. Generated supergoals never become assumptions.
    pub(super) fn impl_super_goals_with_inputs(
        &mut self,
        goal: ImplRegionGoal,
        out: &mut Vec<ImplRegionGoal>,
        depth: u32,
        projection_inputs: Option<&[ImplRegionGoal]>,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT {
            return false;
        }
        if out.iter().any(|g| {
            g.predicate == goal.predicate
                && g.lifetimes == goal.lifetimes
                && g.vars == goal.vars
                && g.bound == goal.bound
        }) {
            return true;
        }
        out.push(goal.clone());
        let args: Vec<_> = std::iter::once(goal.predicate.self_ty)
            .chain(goal.predicate.trait_ref.args.iter().copied())
            .collect();
        let trait_id = goal.predicate.trait_ref.trait_;
        let supers = self
            .sigs
            .traits
            .get(trait_id)
            .map_or(&[][..], |s| &s.supertraits);
        let tables = self
            .sigs
            .regions
            .traits
            .get(trait_id)
            .map_or(&[][..], |r| &r.supertraits);
        if supers.len() != tables.len() {
            return false;
        }
        for (&sup, table) in supers.iter().zip(tables) {
            // Self is the same represented input on every supertrait edge.
            // Reuse its row rather than reselecting an abstract projection.
            // A region-free projection on the current trait also uses this
            // occurrence, including when its output is another supertrait input.
            let Some(mut next) = self.impl_region_goal_with_inputs(
                sup.with_self(Ty::param(0, flux_intern::kw::SelfUpper)),
                &[],
                table,
                &goal.lifetimes,
                &args,
                &goal.vars,
                None,
                true,
                projection_inputs,
                Some(goal.predicate),
            ) else {
                return false;
            };
            for &var in &goal.bound {
                if !next.bound.contains(&var) {
                    next.bound.push(var);
                }
            }
            if !self.impl_super_goals_with_inputs(next, out, depth + 1, projection_inputs) {
                return false;
            }
        }
        true
    }

    /// Prove the equalities on each elaborated trait edge using only the
    /// original impl header environment. In particular, never normalize with
    /// the required equality installed as an assumption of its own proof.
    pub(super) fn impl_super_equalities(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
    ) -> Option<bool> {
        self.impl_equalities(goal, env, false)
    }

    pub(super) fn impl_equalities(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        associated: bool,
    ) -> Option<bool> {
        let args: Vec<_> = std::iter::once(goal.predicate.self_ty)
            .chain(goal.predicate.trait_ref.args.iter().copied())
            .collect();
        let declaration = self.sigs.traits.get(goal.predicate.trait_ref.trait_)?;
        let header_rows = if !associated && !declaration.header_projections.is_empty() {
            flux_ty::regions::trait_bound_regions(
                self.items,
                self.sigs,
                goal.predicate.trait_ref.trait_,
            )?
            .2
        } else {
            Box::default()
        };
        let items = self.items;
        for p in self
            .sigs
            .traits
            .get(goal.predicate.trait_ref.trait_)
            .map_or(&[][..], |s| &s.implied)
            .iter()
            // Keep associated-value equalities separate from Self's
            // supertrait edges, including when the trait has both.
            .filter(|p| {
                let self_param = Ty::param(0, flux_intern::kw::SelfUpper);
                if associated {
                    matches!(p.alias.args.first().map(|t| t.kind()), Some(TyKind::Alias(a)) if a.trait_ == goal.predicate.trait_ref.trait_ && a.args.first() == Some(&self_param) && !flux_ty::regions::has_projection_inputs(items, a))
                } else { p.alias.args.first() == Some(&self_param) }
            })
        {
            // Higher-ranked output equalities are checked by the family
            // declaration checker under that output bound's own universals.
            if associated && self.sigs.regions.traits.get(goal.predicate.trait_ref.trait_)
                .into_iter().flat_map(|traits| traits.families.iter())
                .any(|(_, family)| family.output_projections.iter().any(|output|
                    output.projection == *p && family.output_traits.get(output.bound as usize)
                        .is_some_and(|(_, rows)| rows.bound != 0)))
            { continue; }
            // Associated output contracts retain written lifetime rows,
            // including static references nested in equality RHS tuples.
            let expected_ty = self.normalize(p.ty.subst(&args));
            let table = if associated {
                self.sigs.regions.traits.get(goal.predicate.trait_ref.trait_)
                    .into_iter().flat_map(|r| r.families.iter())
                    .flat_map(|(_, family)| family.output_projections.iter())
                    .find(|projection| &projection.projection == p)
                    .map_or(&[][..], |projection| projection.regions.as_ref())
            } else {
                declaration.header_projections.iter().position(|projection| projection == p)
                    .and_then(|index| header_rows.get(index)).map_or(&[][..], |row| row.as_ref())
            };
            let map = |region| match region {
                Region::Static => Some(STATIC),
                Region::Param(i) => goal.lifetimes.get(i as usize).copied(),
                Region::Erased | Region::Late(_) => None,
            };
            if !self.impl_aliases_known(p.ty, &args)
                && !self.impl_aliases_proven(p.ty, &args, env, 0)
                // The required RHS can select an associated value through
                // Self's original occurrence row, including a reference Self.
                // Retain that row instead of reconstructing erased inputs.
                && !self.instantiated_aliases_proven(p.ty, &args, &goal.vars, env, 0)
                && !self.written_aliases_proven(p.ty, table, &mut { map }, &args, &goal.vars, env, 0)
            {
                return None;
            }
            let expected =
                self.instantiate_sig(p.ty, table, &mut { map }, &args, &goal.vars)?;
            if expected.len() != self.slots(expected_ty) as usize {
                return None;
            }
            // Use the written supertrait edge for the equality's input
            // occurrences. The erased projection arguments lack their rows.
            let mut input_rows = None;
            if !associated
                && let Some(regions) = self.sigs.regions.traits.get(goal.predicate.trait_ref.trait_)
            {
                for (edge, rows) in declaration.supertraits.iter().zip(regions.supertraits.iter()) {
                    if (edge.trait_ == p.alias.trait_
                        || (self.is_fn_output(p.alias)
                            && flux_ty::fn_trait_kind(items, edge.trait_).is_some()))
                        && edge.args == &p.alias.args[1..]
                    {
                        if input_rows.is_some_and(|previous| previous != rows) {
                            input_rows = None;
                            break;
                        }
                        input_rows = Some(rows);
                    }
                }
            }
            let alias_goal = self.impl_region_goal_with_proof(
                flux_ty::Predicate {
                    self_ty: p.alias.args[0],
                    trait_ref: flux_ty::TraitRef {
                        trait_: p.alias.trait_,
                        name: p.alias.trait_name,
                        args: &p.alias.args[1..],
                    },
                },
                &[],
                input_rows.unwrap_or(&TraitRefRegions::default()),
                if input_rows.is_some() { &goal.lifetimes } else { &[] },
                &args,
                &goal.vars,
                Some((env, 0)),
                false,
            )?;
            if !self.impl_prove_super(&alias_goal, env, 0) {
                return None;
            }
            // The proved owner uses normalized arguments. With no declared
            // projection inputs or region rows, use that same identity to
            // find a header equality such as `T: Mul<T, Output = T>` for
            // `Mul<Self::Scalar, Output = Self>` with `Self::Scalar = T`.
            let alias = if associated
                || (!flux_ty::regions::has_declared_projection_inputs(p.alias)
                    && alias_goal.vars.iter().all(Vec::is_empty))
            {
                let alias_args: Vec<_> = std::iter::once(alias_goal.predicate.self_ty)
                    .chain(alias_goal.predicate.trait_ref.args.iter().copied())
                    .collect();
                AliasTy { args: Ty::list(&alias_args), ..p.alias }
            } else {
                let TyKind::Alias(alias) = Ty::alias(p.alias).subst(&args).kind() else {
                    return None;
                };
                alias
            };
            // A family equality belongs to its exact captured input row.
            // Prove its owner before using the declaration in place of a
            // concrete impl selection for the abstract output.
            let family_output = if let TyKind::Alias(owner) = alias.args[0].kind()
                && let Some(row) = alias_goal.vars.first()
                && self.proven_family_output(owner, row, env, 0).is_some()
            {
                self.family_projection_output(alias, &alias_goal.vars, &[], &[])
            } else {
                None
            };
            // A still-abstract output, or an equality inherited from a
            // proven declaration bound, selects no concrete RHS.
            if family_output.is_none()
                && !self.normalization.projections().iter().any(|p| p.alias == alias)
                && self.normalize(Ty::alias(alias)) != Ty::alias(alias)
                && !self.declared_region_free_bound(&alias_goal, env)
            {
                let (imp, impl_args) =
                    self.matching_impl(alias_goal.predicate).or_else(||flux_solve::traits::select_impl(self.items, self.sigs, alias_goal.predicate)
                        .filter(|(_,args)|args.iter().all(|ty|!ty.has_error())))?;
                let value = flux_solve::traits::impl_type(self.sigs, imp, alias.name)?;
                // Proving the outer edge does not prove the selected RHS's
                // nested projection requirements. Discharge those separately.
                if !self.impl_aliases_proven(value, &impl_args, env, 0) {
                    let header: Vec<_> = std::iter::once(alias_goal.predicate.self_ty)
                        .chain(alias_goal.predicate.trait_ref.args.iter().copied())
                        .collect();
                    let binding = self.bind_impl(
                        imp, &impl_args, &header, &alias_goal.vars,
                        &alias_goal.lifetimes, TextRange::default(), 0, Some(env),
                    )?;
                    let rows = binding.types.into_iter().zip(&impl_args).map(|(row, &ty)| {
                        match row {
                            Some(row) => Some(row),
                            None if self.slots(ty) == 0 => Some(Vec::new()),
                            None => None,
                        }
                    }).collect::<Option<Vec<_>>>()?;
                    if !self.instantiated_aliases_proven(value, &impl_args, &rows, env, 0) {
                        // A family in the selected output needs its original
                        // occurrence tables as well as the bound impl inputs.
                        let lifetimes = binding.lifetimes.into_iter().collect::<Option<Vec<_>>>()?;
                        let block = self.sigs.regions.impls.get(imp)?;
                        let table = block.types.iter().find(|(name, _)| *name == alias.name)
                            .map(|(_, table)| table.as_ref());
                        let selections = block.type_selections.iter()
                            .find(|(name, _)| *name == alias.name)
                            .map_or(&[][..], |(_, selections)| selections.as_ref());
                        if !self.associated_value_selections_with_args(
                            value, table, selections, &lifetimes, &impl_args, &rows, env,
                            &mut FxHashMap::default(), false, 0,
                        ) {
                            return None;
                        }
                    }
                }
            }
            let actual_ty = self.header_region_free_output(alias, &alias_goal, env)
                .unwrap_or_else(||self.normalize(Ty::alias(alias)));
            if actual_ty != expected_ty {
                return Some(false);
            }
            let actual = if !p.alias.family_args.is_empty() {
                // Associated-output edges need their own input occurrence
                // tables; do not borrow an erased-equal Self's regions.
                if associated{return None;}
                self.instantiate_sig(Ty::alias(p.alias),&[],&mut |_|None,&args,&goal.vars)?
            } else if let Some(row) = family_output {
                row
            } else if self.slots(actual_ty) == 0 {
                Vec::new()
            } else {
                self.normalize_regions(alias, &alias_goal.vars, 0)?
            };
            if actual.len() != expected.len() {
                return None;
            }
            for (a, b) in actual.into_iter().zip(expected) {
                self.equate(a, b, Category::Boring, TextRange::default());
            }
        }
        Some(true)
    }

    /// Select a candidate header; callers still prove every required bound.
    pub(super) fn matching_impl(
        &self,
        goal: flux_ty::Predicate,
    ) -> Option<(flux_hir::ImplId, Vec<Ty>)> {
        let proof = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            self.normalization.memberships(),
            self.normalization.projections(),
            &self.unsized_params,
        );
        proof
            .candidate(goal)
            .filter(|(_, args)| args.iter().all(|ty| !ty.has_error()))
            // Caller bounds can choose among headers the erased selector
            // cannot distinguish, including bounds on compound const types.
            .or_else(|| proof.select_impl(goal))
    }

    /// Type-only declaration bounds follow from the original header predicates.
    pub(super) fn declared_region_free_bound(
        &self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
    ) -> bool {
        let TyKind::Alias(mut alias) = goal.predicate.self_ty.kind() else {
            return false;
        };
        if !goal.lifetimes.is_empty()
            || !goal.bound.is_empty()
            || goal.vars.iter().any(|row| !row.is_empty())
        {
            return false;
        }
        // Looking up a declared bound can recurse through the projection's
        // owner. Check each owner before dropping the occurrence metadata.
        loop {
            if flux_ty::regions::has_declared_projection_inputs(alias)
                || !self.items.traits[alias.trait_]
                    .generics
                    .lifetimes
                    .is_empty()
                || alias
                    .args
                    .iter()
                    .any(|&ty| flux_ty::regions::slots(self.items, ty) != 0)
            {
                return false;
            }
            let TyKind::Alias(owner) = alias.args[0].kind() else {
                break;
            };
            alias = owner;
        }
        let header: Vec<_> = env.iter().map(|goal| goal.predicate).collect();
        if flux_solve::traits::in_env(self.sigs, &header, goal.predicate) {
            return true;
        }
        // A projected supertrait such as `Iterator<Item: Copy>` comes from
        // the original membership. For a goal with no region slots, its
        // erased predicate carries the entire bound.
        header.iter().any(|predicate| {
            self.sigs
                .traits
                .get(predicate.trait_ref.trait_)
                .is_some_and(|signature| !signature.projected_supertraits.is_empty())
        }) && flux_solve::traits::in_env(
            self.sigs,
            &flux_solve::traits::elaborate(self.sigs, &header),
            goal.predicate,
        )
    }

    pub(super) fn impl_prove_super(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> bool {
        let coinductive =
            flux_solve::traits::is_auto_trait(self.items, goal.predicate.trait_ref.trait_);
        let environment = (env.as_ptr() as usize, env.len());
        if self.declaration_stack.is_empty() {
            self.declaration_memo.reset();
            self.declaration_env = environment;
            self.declaration_untracked = 0;
            self.declaration_family_goals.clone_from(&self.family_goals);
            self.declaration_call_projections
                .clone_from(&self.call_projections);
            self.declaration_late_inputs.clone_from(&self.late_inputs);
            self.declaration_call = (self.call_range, self.proving);
        }
        let original_env =
            self.declaration_env == environment && self.in_original_declaration_scope();
        if coinductive
            && let Some(start) = self
                .declaration_stack
                .iter()
                .position(|(known, _, _)| known == goal)
            && self.declaration_stack[start..]
                .iter()
                .all(|(_, auto, _)| *auto)
        {
            if original_env
                && self.declaration_stack[start..]
                    .iter()
                    .all(|(_, _, original)| *original)
                && let Some(mask) = 1_u128.checked_shl(start as u32)
            {
                self.declaration_memo.use_dependencies(mask);
            } else {
                // A cycle through another assumption scope cannot justify
                // caching the surrounding proof back in this scope.
                self.declaration_untracked = self.declaration_untracked.wrapping_add(1);
            }
            return true;
        }
        // These proofs may add region constraints. Share only a subproof
        // with the same occurrence rows and no change to the proof context.
        // The projection tables only append during proof, and their lengths
        // are part of the key. Other scopes can temporarily replace tables.
        let key = (coinductive && original_env).then(|| (goal.clone(), self.declaration_effects()));
        if let Some(key) = &key
            && let Some(dependencies) = self.declaration_memo.reusable(key, |first| {
                self.declaration_stack[first..]
                    .iter()
                    .all(|(_, auto, original)| *auto && *original)
            })
        {
            self.declaration_memo.use_dependencies(dependencies);
            return true;
        }
        let untracked = self.declaration_untracked;
        let parent = self.declaration_memo.begin_proof();
        self.declaration_stack
            .push((goal.clone(), coinductive, original_env));
        self.declaration_memo.enter();
        let result = self.impl_prove_super_step(goal, env, depth, coinductive);
        let reusable = result
            && untracked == self.declaration_untracked
            && key
                .as_ref()
                .is_some_and(|key| key.1 == self.declaration_effects())
            && self.in_original_declaration_scope();
        if reusable {
            self.declaration_memo.discharge();
        }
        self.declaration_stack.pop();
        self.declaration_memo.leave();
        let dependencies = self.declaration_memo.end_proof(parent);
        if reusable && let Some(key) = key {
            self.declaration_memo.remember(key, dependencies);
        }
        result
    }

    pub(super) fn in_original_declaration_scope(&self) -> bool {
        self.family_goals == self.declaration_family_goals
            && self.call_projections == self.declaration_call_projections
            && self.late_inputs == self.declaration_late_inputs
            && (self.call_range, self.proving) == self.declaration_call
            && self.caller_goals_in_progress.is_none()
    }

    pub(super) fn declaration_effects(&self) -> [usize; 17] {
        [
            self.vars as usize,
            self.constraints.len(),
            self.type_tests.len(),
            self.family_outlives_tests.len(),
            self.errors.len(),
            self.pointer_checks.len(),
            self.projection_outlives.len(),
            self.own_requirements.len(),
            self.own_type_requirements.len(),
            self.known_pairs.len(),
            self.known_types.len(),
            self.normalization.projections().len(),
            self.env_regions.len(),
            self.holes.len(),
            self.hole_pairs.len(),
            self.proven_closures.len(),
            self.output_closures.len(),
        ]
    }

    pub(super) fn prove_declaration_assumption(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
    ) -> bool {
        let range = TextRange::default();
        let mut candidates = Vec::new();
        for known in env.iter().filter(|g| g.predicate == goal.predicate) {
            if known.lifetimes.len() != goal.lifetimes.len()
                || known.vars.len() != goal.vars.len()
                || known
                    .vars
                    .iter()
                    .zip(&goal.vars)
                    .any(|(a, b)| a.len() != b.len())
            {
                continue;
            }
            let mut instantiated = FxHashMap::default();
            let mut equalities = Vec::new();
            for (a, b) in known
                .lifetimes
                .iter()
                .copied()
                .zip(goal.lifetimes.iter().copied())
                .chain(
                    known
                        .vars
                        .iter()
                        .zip(&goal.vars)
                        .flat_map(|(a, b)| a.iter().copied().zip(b.iter().copied())),
                )
            {
                if known.bound.contains(&a) {
                    if let Some(&previous) = instantiated.get(&a) {
                        equalities.push((previous, b));
                    } else {
                        instantiated.insert(a, b);
                    }
                } else {
                    equalities.push((a, b));
                }
            }
            if candidates.is_empty() {
                self.close_known();
            }
            // Prefer an assumption whose rigid universals already agree. Do
            // not let a static-only bound hide a polymorphic bound in scope.
            let conflicts = equalities
                .iter()
                .filter(
                    |(a, b)| match (self.universal_of.get(a), self.universal_of.get(b)) {
                        (Some(&a), Some(&b)) => !self.known(a, b) || !self.known(b, a),
                        _ => false,
                    },
                )
                .count();
            candidates.push((conflicts, equalities));
        }
        if let Some((_, equalities)) = candidates
            .into_iter()
            .min_by_key(|(conflicts, _)| *conflicts)
        {
            for (a, b) in equalities {
                self.equate(a, b, Category::Boring, range);
            }
            return true;
        }
        false
    }

    pub(super) fn impl_prove_super_step(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        depth: u32,
        coinductive: bool,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT {
            return false;
        }
        let range = TextRange::default();
        let sized = self.items.traits[goal.predicate.trait_ref.trait_].lang
            == Some(flux_intern::sym::sized);
        if sized
            || flux_solve::traits::is_builtin_trait(
                self.items,
                goal.predicate.trait_ref.trait_,
                goal.predicate.self_ty,
            )
        {
            // An impl can assume Sized through a written bound such as
            // FromIterator even if its concrete Self is a slice. That
            // conditional impl still cannot be selected without the bound.
            return flux_solve::traits::holds(self.items, self.sigs, &[], goal.predicate)
                || (sized && self.prove_declaration_assumption(goal, env));
        }
        if self.prove_declaration_assumption(goal, env) {
            return true;
        }
        if let TyKind::Opaque(opaque) = goal.predicate.self_ty.kind()
            && flux_solve::traits::opaque_bounds(self.sigs, opaque).contains(&goal.predicate)
            && let Some(own) = goal.vars.first()
        {
            let declared = self.opaque_bound_goals(opaque, own);
            self.close_known();
            if let Some(declared) = declared
                && self.prove_declaration_assumption(goal, &declared)
            {
                return true;
            }
        }
        self.close_known();
        if self.declared_region_free_bound(goal, env) {
            return true;
        }
        if let Some(bounds) = self.associated_output_bounds(goal, env, depth) {
            // The declaration instantiates its bounds on the normalized
            // output. The original owner has now been proved. A zero-slot
            // output can change type here without remapping any regions.
            let mut required = goal.clone();
            let output = self.normalize(required.predicate.self_ty);
            if output != required.predicate.self_ty && self.slots(output) == 0 {
                required.predicate.self_ty = output;
                required.vars[0].clear();
            }
            if bounds
                .iter()
                .any(|bound| bound.predicate == required.predicate)
                && ((coinductive && self.prove_declaration_assumption(&required, &bounds))
                    || self.impl_prove_super(&required, &bounds, depth + 1))
            {
                return true;
            }
        }
        if let Some(proven) = self.prove_auto_super(goal, env, depth) {
            return proven;
        }
        if let Some(bounds) = self.object_super_goals(goal)
            && bounds.iter().any(|bound| bound.predicate == goal.predicate)
        {
            // Membership requires the whole represented Self/argument type to
            // satisfy the declaration, beyond merely forming an object type.
            if self.object_membership_outlives(goal).is_none() {
                return false;
            }
            // These rows come from the object's declared supertraits.
            // Apply them before looking for a recursive auto-trait proof.
            return (coinductive && self.prove_declaration_assumption(goal, &bounds))
                || self.impl_prove_super(goal, &bounds, depth + 1);
        }
        if let TyKind::Dynamic(object) = goal.predicate.self_ty.kind()
            && let (Some(source), Some(required)) = (
                flux_ty::fn_trait_kind(self.items, object.trait_),
                flux_ty::fn_trait_kind(self.items, goal.predicate.trait_ref.trait_),
            )
        {
            if source <= required
                && object.args == goal.predicate.trait_ref.args
                && let Some(signature) = self.stored_callable_object_signature(object)
            {
                let TyKind::Tuple(types) = object.args.first().copied().unwrap_or(Ty::ERROR).kind()
                else {
                    return false;
                };
                let (Some(own), Some(input)) = (goal.vars.first(), goal.vars.get(1)) else {
                    return false;
                };
                let Some(own) = own.get(1..) else {
                    return false;
                };
                let mut offset = 0;
                let mut rows = Vec::new();
                for &ty in types {
                    let count = self.slots(ty) as usize;
                    let Some(row) = input.get(offset..offset + count) else {
                        return false;
                    };
                    rows.push(row.to_vec());
                    offset += count;
                }
                return offset == input.len()
                    && self
                        .pointer_inputs(signature, own, types, &rows, range)
                        .is_some();
            }
            // A callable object's principal supplies its callable membership.
            // Input lifetimes need a separate binder recipe; zero-slot inputs
            // have no relationship to the object's own lifetime bound.
            return source <= required
                && object.args == goal.predicate.trait_ref.args
                && goal.lifetimes.is_empty()
                && goal.vars.len() == 2
                && goal.vars[0].len() == self.slots(goal.predicate.self_ty) as usize
                && goal.vars[1].is_empty()
                && object.args.iter().all(|&ty| self.slots(ty) == 0);
        }
        if flux_ty::fn_trait_kind(self.items, goal.predicate.trait_ref.trait_).is_some()
            && let TyKind::Closure(id, list) = goal.predicate.self_ty.kind()
        {
            if !goal.lifetimes.is_empty()
                || goal.vars.len() != 2
                || goal.vars[0].len() != self.slots(goal.predicate.self_ty) as usize
                || goal.predicate.trait_ref.args.len() != 1
                || goal.vars[1].len() != self.slots(goal.predicate.trait_ref.args[0]) as usize
                || !flux_solve::traits::holds(self.items, self.sigs, &[], goal.predicate)
            {
                return false;
            }
            // Selected callable adapters still invoke the original closure.
            // Reuse its exported requirements with these exact capture/input
            // rows; result relations are proved by the Output equality.
            self.closure_goal(
                id,
                list,
                Some(&goal.vars[0]),
                Some(&goal.vars[1]),
                None,
                range,
            );
            return true;
        }
        if flux_ty::fn_trait_kind(self.items, goal.predicate.trait_ref.trait_).is_some()
            && let TyKind::FnPtr(signature) = goal.predicate.self_ty.kind()
        {
            if !flux_solve::traits::holds(self.items, self.sigs, &[], goal.predicate) {
                return false;
            }
            let Some(&tuple) = goal.predicate.trait_ref.args.first() else {
                return false;
            };
            let TyKind::Tuple(types) = tuple.kind() else {
                return false;
            };
            let (Some(own), Some(input)) = (goal.vars.first(), goal.vars.get(1)) else {
                return false;
            };
            let mut offset = 0;
            let mut rows = Vec::new();
            for &ty in types {
                let count = self.slots(ty) as usize;
                let Some(row) = input.get(offset..offset + count) else {
                    return false;
                };
                rows.push(row.to_vec());
                offset += count;
            }
            return offset == input.len()
                && self
                    .pointer_inputs(signature, own, types, &rows, range)
                    .is_some();
        }
        if flux_ty::fn_trait_kind(self.items, goal.predicate.trait_ref.trait_).is_some()
            && let TyKind::FnDef(def) = goal.predicate.self_ty.kind()
        {
            let ([own, input], [tuple]) = (&goal.vars[..], goal.predicate.trait_ref.args) else {
                return false;
            };
            let TyKind::Tuple(types) = tuple.kind() else {
                return false;
            };
            // Forwarding impls such as `&mut F: FnMut` select this item as
            // their nested callable. Compare its signature against the
            // exact input rows while keeping its lifetime binder independent.
            return goal.lifetimes.is_empty()
                && own.is_empty()
                && input.len() == self.slots(*tuple) as usize
                && self.sigs.regions.fns.get(def.function).is_some_and(|r| {
                    r.owner == 0
                        && r.callback_binder == flux_ty::regions::CallbackBinder::Independent
                })
                && flux_solve::traits::holds(self.items, self.sigs, &[], goal.predicate)
                && self
                    .function_output_with_obligations(
                        goal.predicate.self_ty,
                        types,
                        input,
                        FunctionUse::CallableEquality,
                        None,
                        ItemRegions::Stored(own),
                    )
                    .is_some();
        }
        let selected = self.matching_impl(goal.predicate);
        let Some((imp, args)) = selected else {
            // Built-in, region-free obligations (notably Sized and Copy)
            // need no user impl. Never use erased environment bounds here.
            return goal.vars.iter().all(Vec::is_empty)
                && flux_solve::traits::holds(self.items, self.sigs, &[], goal.predicate);
        };
        let Some(block) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        let header: Vec<_> = std::iter::once(goal.predicate.self_ty)
            .chain(goal.predicate.trait_ref.args.iter().copied())
            .collect();
        let Some(binding) = self.bind_impl(
            imp,
            &args,
            &header,
            &goal.vars,
            &goal.lifetimes,
            range,
            depth,
            Some(env),
        ) else {
            return false;
        };
        let lifetimes: Vec<_> = binding
            .lifetimes
            .into_iter()
            .map(|v| v.unwrap_or_else(|| self.fresh()))
            .collect();
        let type_vars: Vec<_> = binding
            .types
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                v.unwrap_or_else(|| {
                    let n = self.slots(args[i]);
                    self.fresh_list(n)
                })
            })
            .collect();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        for p in block.bounds.iter() {
            match *p {
                Outlives::Region(a, b) => {
                    let (Some(a), Some(b)) = (map(a), map(b)) else {
                        return false;
                    };
                    self.outlives(a, b, Category::Boring, range);
                }
                Outlives::Type(t, b) => {
                    let Some(b) = map(b) else { return false };
                    let instance = t.subst(&args);
                    let Some(vars) = self.instantiate_sig(t, &[], &mut { map }, &args, &type_vars)
                    else {
                        // A field's outlives components can include a hidden
                        // projection. Its declaration-wide static bound is
                        // independent of the field's selection rows.
                        if matches!(instance.kind(), TyKind::Alias(alias)
                            if self.declared_static_output(alias))
                        {
                            continue;
                        }
                        return false;
                    };
                    let instance = self.normalize(instance);
                    self.stored_type_outlives(instance, &vars, b, Category::Boring, range);
                }
            }
        }
        for (k, &p) in self
            .sigs
            .impl_predicates
            .get(imp)
            .map_or(&[][..], |p| p)
            .iter()
            .enumerate()
        {
            let Some(next) = self.impl_region_goal_with_proof(
                p,
                block.bound_selfs.get(k).map_or(&[], |t| t),
                block
                    .bound_traits
                    .get(k)
                    .unwrap_or(&TraitRefRegions::default()),
                &lifetimes,
                &args,
                &type_vars,
                Some((env, depth + 1)),
                false,
            ) else {
                return false;
            };
            if !self.impl_prove_super(&next, env, depth + 1) {
                return false;
            }
        }
        if !self.prove_projection_bounds(
            &block.projection_bounds,
            &lifetimes,
            &args,
            &type_vars,
            env,
            range,
        ) {
            return false;
        }
        let projections = self.sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        for (index, (p, table)) in projections.iter().zip(block.projections.iter()).enumerate() {
            if !self.impl_aliases_known(p.ty, &args)
                && !self.instantiated_aliases_proven(p.ty, &args, &type_vars, env, depth + 1)
            {
                return false;
            }
            let actual_ty = Ty::alias(p.alias).subst(&args);
            // Only the impl header's equalities are assumptions. A selected
            // impl's required equality must also hold after lifetime erasure,
            // including when neither side contributes any region slots.
            let proof = flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                self.normalization.memberships(),
                self.normalization.projections(),
                &self.unsized_params,
            );
            if proof.normalize_ty(actual_ty, None) != proof.normalize_ty(p.ty.subst(&args), None) {
                return false;
            }
            // Replay the written occurrence when an equality needs its
            // binder or its associated family's lifetime arguments.
            let ranked = table.iter().any(|r| matches!(r, Region::Late(_)));
            let callable = self.is_fn_output(p.alias)
                && (ranked
                    || (!table.is_empty() && p.alias.args.iter().any(|&ty| self.slots(ty) != 0)));
            if callable || ranked || p.alias.family_lifetimes != 0 {
                let bounds: Vec<_> = self
                    .sigs
                    .impl_predicates
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .zip(&block.bound_selfs)
                    .zip(&block.bound_traits)
                    .map(|((&predicate, subject), rows)| {
                        (predicate, subject.as_ref(), rows.clone())
                    })
                    .collect();
                let Some(recipe) = self.declared_projection_input(
                    &self.items.impls[imp].generics,
                    projections,
                    index,
                    &bounds,
                    range,
                ) else {
                    return false;
                };
                if !callable {
                    let before = self.errors.len();
                    self.prove_projection(
                        *p,
                        table,
                        Some(&recipe),
                        &lifetimes,
                        &args,
                        &type_vars,
                        range,
                    );
                    if self.errors.len() != before {
                        return false;
                    }
                    continue;
                }
                let TyKind::Alias(actual) = actual_ty.kind() else {
                    return false;
                };
                let key = actual.map_args(|ty| self.normalize(ty));
                if self
                    .env_regions
                    .iter()
                    .filter(|(source, _)| source.map_args(|ty| self.normalize(ty)) == key)
                    .take(2)
                    .count()
                    > 1
                {
                    return false;
                }
                let previous =
                    std::mem::replace(&mut self.call_projections, vec![(*p, table.clone())]);
                let proven = self
                    .callable_output_rows(
                        recipe.predicate,
                        &recipe.subject,
                        &recipe.traits,
                        &lifetimes,
                        &args,
                        &type_vars,
                        range,
                    )
                    .is_some();
                self.call_projections = previous;
                if !proven {
                    return false;
                }
                continue;
            }
            let Some(expected) = self.instantiate_sig(p.ty, table, &mut { map }, &args, &type_vars)
            else {
                return false;
            };
            if expected.is_empty() {
                continue;
            }
            let TyKind::Alias(alias) = actual_ty.kind() else {
                return false;
            };
            // Equal erased input types can still have distinct occurrence
            // rows. Reconstruct this equality's original input arguments,
            // rather than borrow the first erased-equal membership's row.
            let mut alias_vars = Vec::new();
            for &ty in p.alias.args {
                let Some(vars) = self.instantiate_sig(ty, &[], &mut { map }, &args, &type_vars)
                else {
                    return false;
                };
                alias_vars.push(vars);
            }
            let Some(actual) = self.normalize_regions(alias, &alias_vars, depth + 1) else {
                return false;
            };
            if actual.len() != expected.len() {
                return false;
            }
            for (a, b) in actual.into_iter().zip(expected) {
                self.equate(a, b, Category::Boring, range);
            }
        }
        true
    }
}
