//! Associated family occurrence inputs and selected impl template substitution.
use super::*;

struct FamilyInputs {
    alias: AliasTy,
    owner: Vec<Var>,
    inputs: Vec<Vec<Var>>,
    family: Vec<Var>,
    family_inputs: Vec<Vec<Var>>,
}

impl Cx<'_> {
    pub(super) fn assume_projection_bounds(
        &mut self,
        bounds: &[ProjectionOutlives],
        map: impl Fn(Region) -> Option<Var>,
    ) {
        for bound in bounds {
            if let Some(target) = map(bound.target)
                && let Some(row) = bound.regions.iter().copied().map(&map).collect()
            {
                self.projection_outlives.push((bound.ty, row, target));
            }
        }
    }

    pub(super) fn prove_projection_bounds(
        &mut self,
        bounds: &[ProjectionOutlives],
        lifetimes: &[Var],
        args: &[Ty],
        type_vars: &[Vec<Var>],
        env: &[ImplRegionGoal],
        range: TextRange,
    ) -> bool {
        let map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(index) => lifetimes.get(index as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        for bound in bounds {
            let Some(target) = map(bound.target) else {
                return false;
            };
            let Some(row) =
                self.instantiate_sig(bound.ty, &bound.regions, &mut { map }, args, type_vars)
            else {
                return false;
            };
            let instance = self.normalize(bound.ty.subst(args));
            if row.len() != self.slots(instance) as usize {
                return false;
            }
            if let TyKind::Alias(alias) = instance.kind()
                && flux_ty::regions::has_projection_inputs(self.items, alias)
            {
                if !self.constrain_family_outlives(instance, &row, target, env, range) {
                    return false;
                }
            } else {
                self.stored_type_outlives(instance, &row, target, self.proving, range);
            }
        }
        true
    }

    /// An abstract output inherits bounds from its independently proven owner.
    /// Its row captures the owning trait occurrence, not the output's fields.
    pub(super) fn associated_output_bounds(
        &mut self,
        goal: &ImplRegionGoal,
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<Vec<ImplRegionGoal>> {
        let TyKind::Alias(alias) = goal.predicate.self_ty.kind() else {
            return None;
        };
        let row = goal.vars.first()?;
        let (_, mut bounds) = self.proven_family_output(alias, row, env, depth)?;
        if let Some((opaque, own)) = self.opaque_projection_root(goal.predicate.self_ty, row)
            && flux_solve::traits::alias_bounds(self.sigs, &[], goal.predicate.self_ty)
                .contains(&goal.predicate)
        {
            let requested = goal.predicate.self_ty;
            let written = self.instantiate_opaque_goals(
                opaque,
                own,
                (Ty::opaque(opaque), own),
                Some(requested),
                env,
            );
            if let Some(written) = written {
                bounds.extend(written.into_iter().filter(|bound| {
                    bound.predicate.self_ty == requested
                        && bound
                            .vars
                            .first()
                            .is_some_and(|own| self.projection_inputs_equal(own, row))
                }));
            }
        }
        Some(bounds)
    }

    /// Return a declaration's output guarantees only after proving this exact
    /// projection occurrence's owner and family prerequisites.
    pub(super) fn proven_family_output(
        &mut self,
        alias: AliasTy,
        row: &[Var],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<(Vec<Var>, Vec<ImplRegionGoal>)> {
        let (lifetimes, inputs) = self.proven_family_inputs(alias, row, env, depth)?;
        let bounds = self.declared_output_traits(alias, row, &lifetimes, &inputs, depth)?;
        Some((lifetimes, bounds))
    }

    fn proven_family_inputs(
        &mut self,
        alias: AliasTy,
        row: &[Var],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<(Vec<Var>, Vec<Vec<Var>>)> {
        if depth > DECLARATION_RECURSION_LIMIT {
            return None;
        }
        let owner = row.get(..alias.owner_lifetimes as usize)?;
        let mut next = owner.len();
        let mut inputs = Vec::new();
        for &ty in alias.args {
            let end = next.checked_add(self.slots(ty) as usize)?;
            inputs.push(row.get(next..end)?.to_vec());
            next = end;
        }
        let family_end = next.checked_add(alias.family_lifetimes as usize)?;
        let family = row.get(next..family_end)?;
        next = family_end;
        let mut family_inputs = Vec::new();
        for &ty in alias.family_args {
            let end = next.checked_add(self.slots(ty) as usize)?;
            family_inputs.push(row.get(next..end)?.to_vec());
            next = end;
        }
        if next != row.len() {
            return None;
        }
        let owner_goal = ImplRegionGoal {
            predicate: flux_ty::Predicate {
                self_ty: *alias.args.first()?,
                trait_ref: flux_ty::TraitRef {
                    trait_: alias.trait_,
                    name: alias.trait_name,
                    args: &alias.args[1..],
                },
            },
            lifetimes: owner.to_vec(),
            vars: inputs.clone(),
            bound: Vec::new(),
        };
        let assumptions;
        let env = if let TyKind::Opaque(opaque) = owner_goal.predicate.self_ty.kind() {
            // A projection from an opaque result uses the producer's written
            // trait bounds instantiated on this occurrence's captured rows.
            let mut known = env.to_vec();
            known.extend(self.opaque_bound_goals(opaque, inputs.first()?)?);
            assumptions = known;
            assumptions.as_slice()
        } else {
            env
        };
        if !self.impl_prove_super(&owner_goal, env, depth + 1) {
            return None;
        }
        self.family_prerequisites(alias, owner, &inputs, family, &family_inputs)?;
        let lifetimes: Vec<_> = owner.iter().chain(family).copied().collect();
        let types: Vec<_> = inputs.into_iter().chain(family_inputs).collect();
        let schema = self
            .sigs
            .traits
            .get(alias.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1
            .clone();
        // Family-local equalities need their own output region relation.
        // Do not assume them while proving the projection's prerequisites.
        if !schema.projections.is_empty() {
            return None;
        }
        let contract = &self.sigs.regions.traits[alias.trait_]
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1;
        if contract.owner != alias.owner_lifetimes || contract.names.len() != lifetimes.len() {
            return None;
        }
        let args = alias.template_args();
        for (index, &predicate) in schema.predicates.iter().enumerate() {
            let requirement = self.impl_region_goal_with_proof(
                predicate,
                contract.bound_selfs.get(index).map_or(&[], |row| row),
                contract
                    .bound_traits
                    .get(index)
                    .unwrap_or(&TraitRefRegions::default()),
                &lifetimes,
                &args,
                &types,
                Some((env, depth + 1)),
                false,
            )?;
            if !self.impl_prove_super(&requirement, env, depth + 1) {
                return None;
            }
        }
        Some((lifetimes, types))
    }

    /// Use a signature assumption only for the exact projection occurrence.
    /// Bounds obtained from the declaration instead require proving that
    /// occurrence's owner and family prerequisites.
    fn family_outlives_sources(
        &mut self,
        value: Ty,
        row: &[Var],
        env: &[ImplRegionGoal],
    ) -> Option<Vec<Var>> {
        let TyKind::Alias(alias) = value.kind() else {
            return None;
        };
        let contract = &self
            .sigs
            .regions
            .traits
            .get(alias.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1;
        let mut sources: Vec<_> = self
            .projection_outlives
            .iter()
            .filter(|(ty, inputs, _)| *ty == value && self.projection_inputs_equal(inputs, row))
            .map(|(_, _, target)| *target)
            .collect();
        sources.extend(
            self.opaque_projection_outlives(value, row)
                .into_iter()
                .flatten(),
        );
        let static_output = self.declared_static_output(alias);
        // The signature already supplies well-formedness for this occurrence.
        // Reconstructing unrelated output trait bounds adds no outlives facts.
        if !sources.is_empty() && contract.output_outlives.is_empty() && !static_output {
            return Some(sources);
        }
        // Output outlives promises and output trait guarantees are separate
        // consequences of proving the same projection inputs.
        let Some((lifetimes, _)) = self.proven_family_inputs(alias, row, env, 0) else {
            return (!sources.is_empty()).then_some(sources);
        };
        if static_output {
            sources.push(STATIC);
        }
        sources.extend(
            contract
                .output_outlives
                .iter()
                .filter_map(|bound| match *bound {
                    Region::Static => Some(STATIC),
                    Region::Param(index) => lifetimes.get(index as usize).copied(),
                    Region::Erased | Region::Late(_) => None,
                }),
        );
        Some(sources)
    }

    /// Projection identities may pass through invariant local slots. Reuse a
    /// signature fact only when existing constraints already equate every input.
    pub(super) fn projection_inputs_equal(&self, left: &[Var], right: &[Var]) -> bool {
        if left == right {
            return true;
        }
        if left.len() != right.len() {
            return false;
        }
        let edges = Adjacency::new(
            self.vars as usize,
            self.constraints.iter().map(|c| (c.sup, c.sub)),
        );
        let reaches = |start, target| {
            let mut seen = vec![false; self.vars as usize];
            let mut pending = vec![start];
            while let Some(var) = pending.pop() {
                if var == target {
                    return true;
                }
                if std::mem::replace(&mut seen[var as usize], true) {
                    continue;
                }
                pending.extend(edges[var as usize].iter().copied());
                if let Some(&index) = self.universal_of.get(&var) {
                    pending.extend(
                        self.universal
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| self.known(index, *other as u32))
                            .map(|(_, &(var, _))| var),
                    );
                }
            }
            false
        };
        left.iter()
            .zip(right)
            .all(|(&a, &b)| reaches(a, b) && reaches(b, a))
    }

    /// Constrain an inferred call lifetime from an exact associated output row.
    /// Independent bounds can be tested once the call's regions are solved.
    pub(super) fn constrain_family_outlives(
        &mut self,
        value: Ty,
        row: &[Var],
        target: Var,
        env: &[ImplRegionGoal],
        range: TextRange,
    ) -> bool {
        let Some(mut sources) = self.family_outlives_sources(value, row, env) else {
            return false;
        };
        if sources.contains(&STATIC) || sources.contains(&target) {
            return true;
        }
        // A known short borrow of this output does not limit the output's
        // type when all its inputs already establish an independent static bound.
        if row.is_empty() && self.known_type_outlives(value, 0, &mut Vec::new()) {
            return true;
        }
        if sources.is_empty() {
            let TyKind::Alias(alias) = value.kind() else {
                return false;
            };
            for &region in row {
                self.outlives(region, target, Category::CallArgument, range);
            }
            for &argument in alias.template_args().iter() {
                self.type_outlives(argument, target, range);
            }
            return true;
        }
        sources.sort_unstable();
        sources.dedup();
        let mut independent = Vec::new();
        for source in sources {
            if !independent
                .iter()
                .any(|&other| self.projection_inputs_equal(&[source], &[other]))
            {
                independent.push(source);
            }
        }
        // A longer known bound subsumes shorter bounds on the same output.
        // Verify unrelated alternatives against the solved target.
        let Some(source) = independent.iter().copied().find(|&source| {
            independent.iter().all(|&other| {
                source == other
                    || match (
                        self.universal_of.get(&source),
                        self.universal_of.get(&other),
                    ) {
                        (Some(&source), Some(&other)) => self.known(source, other),
                        _ => false,
                    }
            })
        }) else {
            self.family_outlives_tests
                .push((independent, target, range));
            return true;
        };
        self.outlives(source, target, Category::CallArgument, range);
        true
    }

    /// A declaration-wide static output contract does not constrain its owner.
    pub(super) fn declared_static_output(&self, alias: AliasTy) -> bool {
        self.sigs
            .regions
            .traits
            .get(alias.trait_)
            .and_then(|contract| {
                contract
                    .families
                    .iter()
                    .find(|(name, _)| *name == alias.name)
            })
            .is_some_and(|(_, output)| {
                output.output_outlives.contains(&Region::Static)
                    || output.output_traits.iter().any(|(bound, _)| {
                        self.sigs
                            .regions
                            .traits
                            .get(bound.trait_)
                            .is_some_and(|contract| {
                                contract.outlives.iter().any(|requirement| {
                                    matches!(requirement, Outlives::Type(ty, Region::Static)
                            if matches!(ty.kind(), TyKind::Param(param) if param.index == 0))
                                })
                            })
                    })
            })
    }

    /// A declaration proof can use an output lifetime bound from this exact
    /// family occurrence. Captured owner inputs are not the output's fields,
    /// and an erased alias cannot supply a global type-outlives fact.
    pub(super) fn family_output_outlives(
        &mut self,
        value: Ty,
        row: &[Var],
        target: Var,
        env: &[ImplRegionGoal],
    ) -> bool {
        let TyKind::Alias(alias) = value.kind() else {
            return false;
        };
        let Some(sources) = self.family_outlives_sources(value, row, env) else {
            return false;
        };
        let declared = sources.into_iter().any(|source| {
            source == STATIC
                || source == target
                || match (
                    self.universal_of.get(&source),
                    self.universal_of.get(&target),
                ) {
                    (Some(&source), Some(&target)) => self.known(source, target),
                    _ => false,
                }
        });
        if declared {
            return true;
        }
        // A well-formed projection outlives a region when every input does.
        // These are occurrence inputs, not the unknown output's fields. Keep
        // both their concrete regions and their abstract type requirements.
        for &region in row {
            self.outlives(region, target, Category::Boring, self.call_range);
        }
        for &argument in alias.template_args().iter() {
            self.type_outlives(argument, target, self.call_range);
        }
        true
    }

    /// Instantiate declaration bounds with the exact captured projection inputs.
    fn declared_output_traits(
        &mut self,
        alias: AliasTy,
        row: &[Var],
        lifetimes: &[Var],
        inputs: &[Vec<Var>],
        depth: u32,
    ) -> Option<Vec<ImplRegionGoal>> {
        let contract = self
            .sigs
            .regions
            .traits
            .get(alias.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1
            .clone();
        if contract.owner != alias.owner_lifetimes
            || contract.names.len() != lifetimes.len()
            || lifetimes.len() != (alias.owner_lifetimes + alias.family_lifetimes) as usize
            || inputs.len() != alias.args.len() + alias.family_args.len()
        {
            return None;
        }
        let value = Ty::alias(alias);
        let normalized = self.normalize(value);
        // Bounds can name a sibling output such as `Self::Target`. Its
        // selection can use the owner of this exact declaration occurrence.
        let owner = [ImplRegionGoal {
            predicate: flux_solve::traits::alias_predicate(alias),
            vars: inputs[..alias.args.len()].to_vec(),
            lifetimes: lifetimes[..alias.owner_lifetimes as usize].to_vec(),
            bound: Vec::new(),
        }];
        let mut args = alias.template_args();
        let output = Ty::param(args.len() as u32, flux_intern::kw::SelfUpper);
        args.push(value);
        let mut inputs = inputs.to_vec();
        inputs.push(if normalized != value && self.slots(normalized) == 0 {
            Vec::new()
        } else {
            row.to_vec()
        });
        // The bound's Self is the projected output. If an argument names
        // that exact occurrence too (such as `PartialEq`'s default RHS),
        // use the supplied row in both positions.
        let mut bounds = Vec::new();
        let map = |region| match region {
            Region::Param(index) => lifetimes.get(index as usize).copied(),
            Region::Static => Some(STATIC),
            Region::Late(_) | Region::Erased => None,
        };
        for (bound, table) in &contract.output_traits {
            let mut table = table.clone();
            let mut args_of_bound = bound.args.to_vec();
            for (arg, written) in args_of_bound.iter_mut().zip(&mut table.args) {
                let TyKind::Alias(template) = arg.kind() else {
                    continue;
                };
                if arg.subst(&args) != value {
                    continue;
                }
                // A projected receiver's substituted row can add inputs to
                // the occurrence even when the written argument has no slots.
                let mut at = 0;
                let Some(written_inputs) =
                    self.family_inputs(template, written, &mut at, &mut { map }, &args, &inputs)
                else {
                    continue;
                };
                let written_row = written_inputs
                    .owner
                    .iter()
                    .chain(written_inputs.inputs.iter().flatten())
                    .chain(&written_inputs.family)
                    .chain(written_inputs.family_inputs.iter().flatten());
                if at == written.len() && written_row.eq(row) {
                    *written = Box::default();
                    *arg = output;
                }
            }
            let bound = flux_ty::TraitRef {
                args: Ty::list(&args_of_bound),
                ..*bound
            };
            let bound = self.impl_region_goal_with_inputs(
                bound.with_self(output),
                &[],
                &table,
                lifetimes,
                &args,
                &inputs,
                None,
                true,
                Some(&owner),
                None,
            )?;
            if !self.impl_super_goals(bound, &mut bounds, depth + 1) {
                return None;
            }
        }
        Some(bounds)
    }

    /// Instantiate a projection's captured input row before normalizing its
    /// output. Owner and family binders have independent variable arrays.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn instantiate_family<A: AsRef<[Var]>>(
        &mut self,
        alias: AliasTy,
        own: &[Region],
        next: &mut usize,
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[A],
    ) -> Option<Vec<Var>> {
        let FamilyInputs {
            alias: instance,
            owner,
            inputs,
            family,
            family_inputs,
        } = self.family_inputs(alias, own, next, map, args, arg_vars)?;
        self.family_prerequisites(instance, &owner, &inputs, &family, &family_inputs)?;
        if self.family_depth > 32 {
            return None;
        }
        self.family_depth += 1;
        let output = self.family_output(
            instance,
            &owner,
            &inputs,
            &family,
            &family_inputs,
            self.family_depth,
        );
        self.family_depth -= 1;
        output
    }

    /// Preserve the owning inputs even when selecting the associated output
    /// changes its region layout. Output fields cannot prove owner obligations.
    #[allow(clippy::too_many_arguments)]
    fn family_inputs<A: AsRef<[Var]>>(
        &mut self,
        alias: AliasTy,
        own: &[Region],
        next: &mut usize,
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[A],
    ) -> Option<FamilyInputs> {
        let mut owner = Vec::new();
        for _ in 0..alias.owner_lifetimes {
            owner.push(map(*own.get(*next)?)?);
            *next += 1;
        }
        let mut inputs = Vec::new();
        for &ty in alias.args {
            let mut row = Vec::new();
            if !self.inst(ty, own, next, map, args, arg_vars, &mut row) {
                return None;
            }
            inputs.push(row);
        }
        let mut family = Vec::new();
        for _ in 0..alias.family_lifetimes {
            family.push(map(*own.get(*next)?)?);
            *next += 1;
        }
        let mut family_inputs = Vec::new();
        for &ty in alias.family_args {
            let mut row = Vec::new();
            if !self.inst(ty, own, next, map, args, arg_vars, &mut row) {
                return None;
            }
            family_inputs.push(row);
        }
        let instance = if args.is_empty() {
            alias
        } else {
            let TyKind::Alias(instance) = Ty::alias(alias).subst(args).kind() else {
                return None;
            };
            instance
        };
        // Each nested projection has supplied its selected output row.
        // Select the outer owner using those output types as well, retaining
        // the independently reconstructed region rows.
        let instance = instance.map_args(|ty| self.normalize(ty));
        if instance
            .args
            .iter()
            .zip(&inputs)
            .chain(instance.family_args.iter().zip(&family_inputs))
            .any(|(&ty, row)| self.slots(ty) as usize != row.len())
        {
            return None;
        }
        Some(FamilyInputs {
            alias: instance,
            owner,
            inputs,
            family,
            family_inputs,
        })
    }

    /// Validate projections nested under written references and aggregates
    /// from their input occurrence tables, rather than from selected outputs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn written_aliases_proven(
        &mut self,
        ty: Ty,
        own: &[Region],
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> bool {
        if depth > DECLARATION_RECURSION_LIMIT {
            return false;
        }
        if let TyKind::Alias(alias) = ty.kind() {
            return if flux_ty::regions::has_projection_inputs(self.items, alias) {
                self.written_family_alias_proven(alias, own, map, args, arg_vars, env)
            } else {
                self.instantiated_aliases_proven(ty, args, arg_vars, env, depth + 1)
            };
        }
        if let TyKind::Param(_) = ty.kind() {
            return self.instantiated_aliases_proven(ty, args, arg_vars, env, depth + 1);
        }
        let (children, mut at): (Vec<_>, usize) = match ty.kind() {
            TyKind::Ref(_, child) => (vec![child], 1),
            TyKind::Adt(adt, children) => (
                children.to_vec(),
                self.items.structs[adt.strukt].generics.lifetimes.len(),
            ),
            TyKind::Dynamic(_) | TyKind::FnPtr(_) | TyKind::Opaque(_) => return false,
            _ => (ty.children().collect(), 0),
        };
        for child in children {
            let end = at + flux_ty::regions::slots(self.items, child);
            let Some(row) = own.get(at..end) else {
                return false;
            };
            if !self.written_aliases_proven(child, row, map, args, arg_vars, env, depth + 1) {
                return false;
            }
            at = end;
        }
        at == own.len()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn written_family_alias_proven(
        &mut self,
        alias: AliasTy,
        own: &[Region],
        map: &mut dyn FnMut(Region) -> Option<Var>,
        args: &[Ty],
        arg_vars: &[Vec<Var>],
        env: &[ImplRegionGoal],
    ) -> bool {
        let mut next = 0;
        let Some(inputs) = self.family_inputs(alias, own, &mut next, map, args, arg_vars) else {
            return false;
        };
        if next != own.len() {
            return false;
        }
        let row = inputs
            .owner
            .iter()
            .chain(inputs.inputs.iter().flatten())
            .chain(inputs.family.iter())
            .chain(inputs.family_inputs.iter().flatten())
            .copied()
            .collect::<Vec<_>>();
        self.proven_family_inputs(inputs.alias, &row, env, 0)
            .is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn family_prerequisites(
        &mut self,
        alias: AliasTy,
        owner: &[Var],
        inputs: &[Vec<Var>],
        family: &[Var],
        family_inputs: &[Vec<Var>],
    ) -> Option<()> {
        let decl = self
            .sigs
            .regions
            .traits
            .get(alias.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1
            .clone();
        if decl.owner as usize != owner.len() || decl.names.len() != owner.len() + family.len() {
            return None;
        }
        let lifetimes: Vec<_> = owner.iter().chain(family).copied().collect();
        let types: Vec<_> = inputs.iter().chain(family_inputs).cloned().collect();
        let args = alias.template_args();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        for prerequisite in &decl.outlives {
            match *prerequisite {
                Outlives::Region(a, b) => {
                    self.outlives(map(a)?, map(b)?, Category::CallArgument, self.call_range)
                }
                Outlives::Type(ty, b) => {
                    let b = map(b)?;
                    let vars = self.bound_slots(ty, &args, &types)?;
                    self.stored_type_outlives(
                        self.normalize(ty.subst(&args)),
                        &vars,
                        b,
                        Category::CallArgument,
                        self.call_range,
                    );
                }
            }
        }
        Some(())
    }

    /// An ordinary associated equality has no family-local arguments, but
    /// trait lifetime parameters still belong to the original bound occurrence.
    pub(super) fn ordinary_projection_output(
        &mut self,
        alias: AliasTy,
        owner: &[Var],
        inputs: &[Vec<Var>],
    ) -> Option<Vec<Var>> {
        if alias.owner_lifetimes as usize != owner.len()
            || alias.family_lifetimes != 0
            || !alias.family_args.is_empty()
        {
            return None;
        }
        let normalized = alias.map_args(|ty| self.normalize(ty));
        if normalized != alias {
            if normalized.args.len() != inputs.len()
                || normalized
                    .args
                    .iter()
                    .zip(inputs)
                    .any(|(&ty, row)| self.slots(ty) as usize != row.len())
            {
                return None;
            }
            // Input occurrences were instantiated before selection. Their
            // types must reflect any associated outputs proved along the way.
            return self.ordinary_projection_output(normalized, owner, inputs);
        }
        if owner.is_empty() && !flux_ty::regions::has_projection_inputs(self.items, alias) {
            if let Some(opaque) = self.opaque_declares_equality(alias) {
                self.opaque_equality_output(opaque, alias, owner, inputs)
            } else {
                self.normalize_regions(alias, inputs, 0)
            }
        } else {
            self.family_prerequisites(alias, owner, inputs, &[], &[])?;
            self.family_output(alias, owner, inputs, &[], &[], 0)
        }
    }

    pub(super) fn family_output_for_bound(
        &mut self,
        alias: AliasTy,
        goal: &ImplRegionGoal,
        family: &[Var],
    ) -> Option<Vec<Var>> {
        // The goal's table describes the normalized input types. Use those
        // same owners when looking up an equality or selecting its impl.
        let alias = alias.map_args(|ty| self.normalize(ty));
        if alias.family_lifetimes as usize != family.len()
            || alias.owner_lifetimes != 0
            || !alias.family_args.is_empty()
        {
            return None;
        }
        self.family_prerequisites(alias, &goal.lifetimes, &goal.vars, family, &[])?;
        self.family_output(alias, &goal.lifetimes, &goal.vars, family, &[], 0)
    }

    /// The selected RHS is expressed in selected header parameters followed
    /// by family parameters, never the trait's erased membership arguments.
    #[allow(clippy::too_many_arguments)]
    fn family_output(
        &mut self,
        alias: AliasTy,
        owner: &[Var],
        inputs: &[Vec<Var>],
        family: &[Var],
        family_inputs: &[Vec<Var>],
        depth: u32,
    ) -> Option<Vec<Var>> {
        if let Some(output) = self.quantified_object_output(alias, owner, inputs) {
            return Some(output);
        }
        if let Some(scheme) = self.caller_projection_equality(alias).ok()? {
            return self.projection_equality_output(&scheme, owner, inputs, family);
        }
        if family.is_empty()
            && family_inputs.is_empty()
            && let Some(opaque) = self.opaque_declares_equality(alias)
        {
            // Instantiate the declared result before embedding it in a
            // return type. The opaque receiver's captures are inputs to the
            // equality, and do not necessarily occur in its output.
            return self.opaque_equality_output(opaque, alias, owner, inputs);
        }
        if family.is_empty()
            && family_inputs.is_empty()
            && matches!(
                alias.args.first().map(|t| t.kind()),
                Some(TyKind::Dynamic(_))
            )
        {
            if !owner.is_empty() {
                self.prove(
                    flux_solve::traits::alias_predicate(alias),
                    inputs,
                    owner,
                    self.call_range,
                    depth,
                );
            }
            return self.normalize_regions(alias, inputs, depth);
        }
        if depth > 32 {
            return None;
        }
        let goal = flux_ty::Predicate {
            self_ty: alias.args[0],
            trait_ref: flux_ty::TraitRef {
                trait_: alias.trait_,
                name: alias.trait_name,
                args: &alias.args[1..],
            },
        };
        if let Some(row) = self.family_projection_output(alias, inputs, owner, family) {
            return Some(row);
        }
        if owner.is_empty()
            && family.is_empty()
            && family_inputs.is_empty()
            && let Some(row) = self.opaque_inherited_output(alias, inputs)
        {
            return Some(row);
        }
        // A represented equality in the original caller environment supplies
        // the output row. Own type/const arguments remain part of alias identity.
        if owner.is_empty()
            && family.is_empty()
            && let Some((_, row)) = self.env_regions.iter().find(|(known, _)| *known == alias)
        {
            return Some(row.clone());
        }
        let opaque_membership = if let TyKind::Opaque(opaque) = goal.self_ty.kind() {
            flux_solve::traits::opaque_bounds(self.sigs, opaque).contains(&goal)
                && self.normalize(Ty::alias(alias)) == Ty::alias(alias)
        } else {
            false
        };
        let selected = if opaque_membership {
            None
        } else {
            flux_solve::traits::select_definite_impl(self.items, self.sigs, goal)
        };
        if let Some((imp, args)) = &selected
            && let Some(element) = self.forwarded_parameter_projection(*imp, alias, args)
            && let [row] = inputs
            && row.len() == self.slots(element) as usize
            && row.iter().all(|&var| var < self.vars)
            && self.normalize(Ty::alias(alias)) == element
        {
            // The receiver's parameter already owns this exact row. An unconditional
            // impl with this RHS needs no caller assumptions or new binders.
            return Some(row.clone());
        }
        let mut assumptions = if self.body.owner.is_some() {
            self.caller_region_goals()
        } else {
            self.family_goals.clone()
        };
        if let TyKind::Opaque(opaque) = goal.self_ty.kind() {
            assumptions.extend(self.opaque_bound_goals(opaque, inputs.first()?)?);
        }
        // A caller's abstract owner does not establish the conditions of a
        // blanket impl. For example, `&T: IntoIterator` does not imply that
        // `&T: Iterator`, although the latter would select IntoIterator's
        // blanket impl. Keep the original abstract occurrence in that case.
        let requirement = ImplRegionGoal {
            predicate: goal,
            lifetimes: owner.to_vec(),
            vars: inputs.to_vec(),
            bound: Vec::new(),
        };
        let abstract_owner = selected.is_none()
            && (assumptions.iter().any(|known| known.predicate == goal)
                || self
                    .associated_output_bounds(&requirement, &assumptions, depth + 1)
                    .is_some_and(|bounds| bounds.iter().any(|known| known.predicate == goal)));
        if abstract_owner
            && !self.impl_prove_super(
                &ImplRegionGoal {
                    predicate: goal,
                    lifetimes: owner.to_vec(),
                    vars: inputs.to_vec(),
                    bound: Vec::new(),
                },
                &assumptions,
                depth + 1,
            )
        {
            return None;
        }
        let chosen = if abstract_owner {
            None
        } else {
            selected.or_else(|| self.matching_impl(goal))
        };
        let Some((imp, header_args)) = chosen else {
            // An abstract projection keeps its occurrence inputs. Its declared
            // output lifetime bounds are applied separately, not invented from
            // a chosen impl or another occurrence of the same erased Ty.
            let mut row = owner.to_vec();
            row.extend(inputs.iter().flatten().copied());
            row.extend(family);
            row.extend(family_inputs.iter().flatten().copied());
            return Some(row);
        };
        // A closure inside a constant has a body to generate constraints
        // for, even though it has no enclosing function.
        if self.body.owner.is_none() && self.body.upvars.is_none() {
            let requirement = ImplRegionGoal {
                predicate: goal,
                lifetimes: owner.to_vec(),
                vars: inputs.to_vec(),
                bound: Vec::new(),
            };
            if !self.impl_prove_super(&requirement, &self.family_goals.clone(), depth) {
                return None;
            }
        } else {
            self.prove(goal, inputs, owner, self.call_range, depth);
        }
        let binding = self.bind_impl(
            imp,
            &header_args,
            alias.args,
            inputs,
            owner,
            self.call_range,
            depth,
            Some(&assumptions),
        )?;
        let impl_regions = self.sigs.regions.impls.get(imp)?;
        let template = impl_regions
            .families
            .iter()
            .find(|(name, _)| *name == alias.name)?
            .1
            .clone();
        if template.owner as usize != binding.lifetimes.len()
            || template.names.len() != binding.lifetimes.len() + family.len()
        {
            return None;
        }
        let mut lifetimes: Vec<_> = binding.lifetimes.iter().copied().collect::<Option<_>>()?;
        lifetimes.extend(family);
        let mut types = Vec::new();
        for (index, row) in binding.types.into_iter().enumerate() {
            match row {
                Some(row) => types.push(row),
                None if self.slots(self.normalize(header_args[index])) == 0 => {
                    types.push(Vec::new())
                }
                None => return None,
            }
        }
        // A zero-sized/scalar output still selects this impl. Its type-only
        // outlives predicates must not disappear with an empty output row.
        for prerequisite in &impl_regions.bounds {
            let header_map = |r| match r {
                Region::Static => Some(STATIC),
                Region::Param(i) => lifetimes.get(i as usize).copied(),
                _ => None,
            };
            match *prerequisite {
                Outlives::Region(a, b) => self.outlives(
                    header_map(a)?,
                    header_map(b)?,
                    Category::CallArgument,
                    self.call_range,
                ),
                Outlives::Type(ty, b) => {
                    let b = header_map(b)?;
                    let vars = self.bound_slots(ty, &header_args, &types)?;
                    self.stored_type_outlives(
                        self.normalize(ty.subst(&header_args)),
                        &vars,
                        b,
                        Category::CallArgument,
                        self.call_range,
                    );
                }
            }
        }
        types.extend(family_inputs.iter().cloned());
        let mut args = header_args.clone();
        args.extend(alias.family_args);
        let value = flux_solve::traits::impl_type(self.sigs, imp, alias.name)?;
        let mut map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        let result = self.instantiate_sig(value, &template.value, &mut map, &args, &types)?;
        // This header and its lifetime requirements have now been proved.
        // Preserve its type substitution even when the erased selector could
        // not infer the impl's bounds from generic inputs on its own.
        let ty = value.subst(&args);
        if ty != Ty::alias(alias)
            && !self
                .normalization
                .projections()
                .iter()
                .any(|known| known.alias == alias)
        {
            self.normalization
                .projections_mut()
                .push(flux_ty::Projection { alias, ty });
        }
        Some(result)
    }

    /// Recognize unconditional impls whose output is the entire region row
    /// of a single receiver parameter.
    fn forwarded_parameter_projection(
        &self,
        imp: flux_hir::ImplId,
        alias: AliasTy,
        args: &[Ty],
    ) -> Option<Ty> {
        let [receiver] = alias.args else { return None };
        let (element, parameter) = match (receiver.kind(), self.sigs.impls[imp].kind()) {
            (TyKind::Array(element, _), TyKind::Array(parameter, _)) => (element, parameter),
            (TyKind::Adt(actual, [element]), TyKind::Adt(pattern, [parameter]))
                if actual.strukt == pattern.strukt
                    && self.items.structs[actual.strukt]
                        .generics
                        .lifetimes
                        .is_empty() =>
            {
                (*element, *parameter)
            }
            _ => return None,
        };
        let TyKind::Param(param) = parameter.kind() else {
            return None;
        };
        let declaration = self.sigs.traits.get(alias.trait_)?;
        let impl_regions = self.sigs.regions.impls.get(imp)?;
        let value = flux_solve::traits::impl_type(self.sigs, imp, alias.name)?;
        (args.get(param.index as usize) == Some(&element)
            && value == parameter
            && alias.owner_lifetimes == 0
            && alias.family_lifetimes == 0
            && alias.family_args.is_empty()
            && declaration.supertraits.is_empty()
            && self
                .sigs
                .regions
                .traits
                .get(alias.trait_)?
                .outlives
                .is_empty()
            && self
                .sigs
                .trait_predicates
                .get(alias.trait_)
                .is_none_or(|p| p.is_empty())
            && self
                .sigs
                .impl_predicates
                .get(imp)
                .is_none_or(|p| p.is_empty())
            && self
                .sigs
                .impl_projections
                .get(imp)
                .is_none_or(|p| p.is_empty())
            && impl_regions.bounds.is_empty()
            && impl_regions.projection_bounds.is_empty()
            && impl_regions.names.is_empty()
            && impl_regions.self_ty.is_empty()
            && impl_regions.trait_lifetimes.is_empty()
            && impl_regions.trait_args.is_empty())
        .then_some(element)
    }
}

/// Check each family under universal owner and family binders, even when no
/// expression projects it. Neither declaration may silently add prerequisites.
pub(super) fn impl_family_values_match(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
) -> Option<bool> {
    let Some(trait_ref) = sigs.impl_traits.get(imp).copied() else {
        return Some(true);
    };
    let Some(block) = sigs.regions.impls.get(imp) else {
        return Some(true);
    };
    for definition in &items.impls[imp].types {
        let Some((_, decl)) = sigs
            .regions
            .traits
            .get(trait_ref.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == definition.name)
        else {
            continue;
        };
        let Some((_, actual)) = block
            .families
            .iter()
            .find(|(name, _)| *name == definition.name)
        else {
            continue;
        };
        let declaration = items.traits[trait_ref.trait_]
            .types
            .iter()
            .find(|f| f.name == definition.name)?;
        let bindings = declaration
            .bounds
            .iter()
            .flat_map(|b| b.path.args.iter().flatten())
            .map(|a| a.bindings.len())
            .sum::<usize>();
        let implicit_sized = sigs.builtins.sized.is_some_and(|sized| {
            !declaration.maybe_unsized
                && (!declaration.generics.lifetimes.is_empty()
                    || !declaration.generics.params.is_empty())
                && !sigs.traits.get(trait_ref.trait_).is_some_and(|signature| {
                    signature
                        .type_bounds
                        .iter()
                        .any(|(name, bound)| *name == definition.name && bound.trait_ == sized)
                })
        });
        if decl.output_traits.len() != declaration.bounds.len() + usize::from(implicit_sized)
            || decl.output_projections.len() != bindings
            || actual.value.len()
                != flux_ty::regions::slots(
                    items,
                    flux_solve::traits::impl_type(sigs, imp, definition.name)?,
                )
        {
            return None;
        }
        if decl.owner == 0
            && decl.names.is_empty()
            && definition.generics.params.is_empty()
            && decl.output_outlives.is_empty()
            && decl.output_traits.iter().all(|(_, rows)| rows.bound == 0)
        {
            continue;
        }
        if decl.owner as usize > decl.names.len() || actual.owner as usize > actual.names.len() {
            return None;
        }
        if decl.names.len() - decl.owner as usize != actual.names.len() - actual.owner as usize {
            return Some(false);
        }
        for reverse in [false, true] {
            let body = Body::empty(None);
            let none = Requirements::default();
            let mut cx = Cx::new(&body, items, sigs, &none);
            let (mut lifetimes, mut env) = cx.impl_header_environment(imp)?;
            for index in actual.owner as usize..actual.names.len() {
                lifetimes.push(cx.new_universal(format!("'family{index}")));
            }
            let map_impl = |r| match r {
                Region::Static => Some(STATIC),
                Region::Param(index) => lifetimes.get(index as usize).copied(),
                _ => None,
            };
            let mut owner = Vec::new();
            for &r in &block.trait_lifetimes {
                owner.push(map_impl(r)?);
            }
            let mut declaration_lifetimes = owner.clone();
            declaration_lifetimes.extend(&lifetimes[actual.owner as usize..]);
            let map_decl = |r| match r {
                Region::Static => Some(STATIC),
                Region::Param(index) => declaration_lifetimes.get(index as usize).copied(),
                _ => None,
            };
            let self_ty = sigs.impls[imp];
            let mut args = vec![self_ty];
            args.extend(trait_ref.args);
            let header_count = items.impls[imp].generics.params.len();
            for (index, param) in definition.generics.params.iter().enumerate() {
                args.push(Ty::param((header_count + index) as u32, param.name));
            }
            let mut inputs =
                vec![cx.instantiate_sig(self_ty, &block.self_ty, &mut { map_impl }, &[], &[])?];
            for (&ty, row) in trait_ref.args.iter().zip(block.trait_args.iter()) {
                inputs.push(cx.instantiate_sig(ty, row, &mut { map_impl }, &[], &[])?);
            }
            inputs.extend(definition.generics.params.iter().map(|_| Vec::new()));
            let (assumptions, requirements) = if reverse {
                (&actual.outlives, &decl.outlives)
            } else {
                (&decl.outlives, &actual.outlives)
            };
            for assumption in assumptions {
                let (a, b) = match *assumption {
                    Outlives::Region(a, b) => (Some(a), b),
                    Outlives::Type(ty, b) => {
                        let mapped = if reverse { map_impl(b)? } else { map_decl(b)? };
                        let instance = if reverse { ty } else { ty.subst(&args) };
                        for component in
                            flux_ty::regions::outlives_type_components(items, sigs, instance)
                        {
                            cx.known_types.push((component, mapped));
                        }
                        if !reverse {
                            for v in cx.bound_slots(ty, &args, &inputs)? {
                                cx.known_pairs.push((v, mapped));
                            }
                        }
                        continue;
                    }
                };
                let mapper = if reverse {
                    &map_impl as &dyn Fn(Region) -> Option<Var>
                } else {
                    &map_decl
                };
                cx.known_pairs.push((mapper(a?)?, mapper(b)?));
            }
            if let Some(schema) = sigs
                .impl_families
                .get(imp)
                .and_then(|families| families.iter().find(|(name, _)| *name == definition.name))
                .map(|(_, schema)| schema)
            {
                for (index, &predicate) in schema.predicates.iter().enumerate() {
                    let goal = cx.impl_region_goal(
                        predicate,
                        actual.bound_selfs.get(index).map_or(&[], |row| row),
                        actual
                            .bound_traits
                            .get(index)
                            .unwrap_or(&TraitRefRegions::default()),
                        &lifetimes,
                        &[],
                        &[],
                    )?;
                    if !cx.impl_super_goals(goal, &mut env, 0) {
                        return None;
                    }
                    cx.normalization.memberships_mut().push(predicate);
                }
                for (projection, table) in schema.projections.iter().zip(actual.projections.iter())
                {
                    let row =
                        cx.instantiate_sig(projection.ty, table, &mut { map_impl }, &[], &[])?;
                    cx.normalization.projections_mut().push(*projection);
                    cx.env_regions.push((projection.alias, row));
                }
                cx.family_goals = env.clone();
            }
            cx.close_known();
            for requirement in requirements {
                let mapper = if reverse {
                    &map_decl as &dyn Fn(Region) -> Option<Var>
                } else {
                    &map_impl
                };
                match *requirement {
                    Outlives::Region(a, b) => cx.outlives(
                        mapper(a)?,
                        mapper(b)?,
                        Category::Boring,
                        definition.item_range,
                    ),
                    Outlives::Type(ty, b) => {
                        let b = mapper(b)?;
                        if reverse {
                            for v in cx.bound_slots(ty, &args, &inputs)? {
                                cx.outlives(v, b, Category::Boring, definition.item_range);
                            }
                        }
                        let ty = if reverse { ty.subst(&args) } else { ty };
                        cx.type_outlives(ty, b, definition.item_range);
                    }
                }
            }
            if !reverse {
                let value = flux_solve::traits::impl_type(sigs, imp, definition.name)?;
                let row = cx.instantiate_sig(value, &actual.value, &mut { map_impl }, &[], &[])?;
                if !cx.adt_declaration_uses(value, &row, &env)? {
                    return Some(false);
                }
                for &bound in &decl.output_outlives {
                    let target = map_decl(bound)?;
                    if cx.family_output_outlives(value, &row, target, &env) {
                        continue;
                    }
                    cx.stored_type_outlives(
                        value,
                        &row,
                        target,
                        Category::Boring,
                        definition.item_range,
                    );
                }
                for (bound, tables) in &decl.output_traits {
                    let named: Vec<_> = (0..tables.bound)
                        .map(|index| cx.new_universal(format!("'output{index}")))
                        .collect();
                    cx.close_known();
                    let map_output = |r| match r {
                        Region::Late(index) => named.get(index as usize).copied(),
                        r => map_decl(r),
                    };
                    let mut vars = vec![row.clone()];
                    for (&ty, table) in bound.args.iter().zip(tables.args.iter()) {
                        vars.push(cx.instantiate_sig(
                            ty,
                            table,
                            &mut { map_output },
                            &args,
                            &inputs,
                        )?);
                    }
                    let trait_lifetimes = tables
                        .lifetimes
                        .iter()
                        .map(|&r| map_output(r))
                        .collect::<Option<_>>()?;
                    let bound = bound.subst(&args);
                    let bound = flux_ty::TraitRef {
                        args: Ty::list(
                            &bound
                                .args
                                .iter()
                                .map(|&ty| cx.normalize(ty))
                                .collect::<Vec<_>>(),
                        ),
                        ..bound
                    };
                    let goal = ImplRegionGoal {
                        predicate: bound.with_self(cx.normalize(value)),
                        lifetimes: trait_lifetimes,
                        vars,
                        bound: named,
                    };
                    if !cx.impl_prove_super(&goal, &env, 0) {
                        return Some(false);
                    }
                }
                for (index, output) in decl.output_projections.iter().enumerate() {
                    let projection = &output.projection;
                    let table = &output.regions;
                    let (_, owner_table) = decl.output_traits.get(output.bound as usize)?;
                    let bound: Vec<_> = (0..owner_table.bound)
                        .map(|index| cx.new_universal(format!("'output{index}")))
                        .collect();
                    cx.close_known();
                    let map_output = |r| match r {
                        Region::Late(index) => bound.get(index as usize).copied(),
                        r => map_decl(r),
                    };
                    let expected = cx.instantiate_sig(
                        projection.ty,
                        table,
                        &mut { map_output },
                        &args,
                        &inputs,
                    )?;
                    let alias = projection
                        .alias
                        .map_args(|ty| cx.normalize(ty.subst(&args)));
                    if !alias.family_args.is_empty()
                        || (alias.family_lifetimes != 0 && owner_table.bound != 0)
                    {
                        return None;
                    }
                    let binding = decl.output_projections[..index]
                        .iter()
                        .filter(|previous| previous.bound == output.bound)
                        .count();
                    let family = owner_table
                        .associated_inputs
                        .get(binding)
                        .map_or(&[][..], |row| row);
                    if family.len() != alias.family_lifetimes as usize {
                        return None;
                    }
                    let family = family
                        .iter()
                        .copied()
                        .map(map_output)
                        .collect::<Option<Vec<_>>>()?;
                    let actual_ty = cx.normalize(Ty::alias(alias));
                    let expected_ty = cx.normalize(projection.ty.subst(&args));
                    if actual_ty != expected_ty {
                        return Some(false);
                    }
                    let self_vars = row.clone();
                    let mut alias_vars = vec![self_vars];
                    for &arg in &alias.args[1..] {
                        let n = cx.slots(arg);
                        if n != 0 {
                            return None;
                        }
                        alias_vars.push(Vec::new());
                    }
                    let actual = if alias.owner_lifetimes != 0 || !family.is_empty() {
                        let owner = owner_table
                            .lifetimes
                            .iter()
                            .map(|&r| map_output(r))
                            .collect::<Option<Vec<_>>>()?;
                        cx.family_prerequisites(alias, &owner, &alias_vars, &family, &[])?;
                        cx.family_output(alias, &owner, &alias_vars, &family, &[], 0)?
                    } else {
                        cx.normalize_regions(alias, &alias_vars, 0)?
                    };
                    if actual.len() != expected.len() {
                        return None;
                    }
                    for (a, b) in actual.into_iter().zip(expected) {
                        cx.equate(a, b, Category::Boring, definition.item_range);
                    }
                }
            }
            let solution = cx.solve(&Points::new(&body), &[], &[]);
            if !cx.check_universal(&solution).is_empty()
                || !cx.check_type_tests(&solution).is_empty()
                || !cx.errors.is_empty()
            {
                return Some(false);
            }
        }
    }
    Some(true)
}

impl Cx<'_> {
    /// Bounds on a family are available only through its original owning
    /// predicate, with the owner and family lifetimes from this exact value.
    pub(super) fn caller_family_bound(
        &mut self,
        goal: flux_ty::Predicate,
        vars: &[Vec<Var>],
        trait_lifetimes: &[Var],
        range: TextRange,
    ) -> bool {
        let TyKind::Alias(alias) = goal.self_ty.kind() else {
            return false;
        };
        if self.family_depth > 32 {
            return false;
        }
        self.family_depth += 1;
        let result = (|| -> Option<bool> {
            let row = vars.first()?;
            let mut next = 0;
            let owner = row.get(..alias.owner_lifetimes as usize)?.to_vec();
            next += owner.len();
            let mut inputs = Vec::new();
            for &ty in alias.args {
                let count = self.slots(ty) as usize;
                inputs.push(row.get(next..next + count)?.to_vec());
                next += count;
            }
            let family = row
                .get(next..next + alias.family_lifetimes as usize)?
                .to_vec();
            next += family.len();
            let mut family_inputs = Vec::new();
            for &ty in alias.family_args {
                let count = self.slots(ty) as usize;
                family_inputs.push(row.get(next..next + count)?.to_vec());
                next += count;
            }
            if next != row.len() {
                return None;
            }
            let lifetimes: Vec<_> = owner.iter().chain(&family).copied().collect();
            let types: Vec<_> = inputs.iter().chain(&family_inputs).cloned().collect();
            let bounds = self.declared_output_traits(alias, row, &lifetimes, &types, 0)?;
            self.close_known();
            let equalities = self.caller_goal_equalities(&bounds, goal, vars, trait_lifetimes)?;
            let owner_goal = flux_ty::Predicate {
                self_ty: alias.args[0],
                trait_ref: flux_ty::TraitRef {
                    trait_: alias.trait_,
                    name: alias.trait_name,
                    args: &alias.args[1..],
                },
            };
            if matches!(owner_goal.self_ty.kind(), TyKind::Opaque(_)) {
                // Opaque owners carry their contract at the occurrence, not
                // in the enclosing function's written where clauses.
                self.prove(owner_goal, &inputs, &owner, range, 0);
            } else if !self.caller_bound(owner_goal, &inputs, &owner, range) {
                return Some(false);
            }
            self.family_prerequisites(alias, &owner, &inputs, &family, &family_inputs)?;
            for (a, b) in equalities {
                self.equate(a, b, Category::CallArgument, range);
            }
            Some(true)
        })()
        .unwrap_or(false);
        self.family_depth -= 1;
        result
    }
}

impl Cx<'_> {
    /// Forward an associated equality on one family without retaining the
    /// temporary receiver borrow of an iterator adapter's `next` call.
    pub(super) fn family_projection_output(
        &mut self,
        alias: AliasTy,
        arg_vars: &[Vec<Var>],
        outer_owner: &[Var],
        outer_family: &[Var],
    ) -> Option<Vec<Var>> {
        let TyKind::Alias(owner_alias) = alias.args.first()?.kind() else {
            return None;
        };
        if self.family_depth > 32 {
            return None;
        }
        let row = arg_vars.first()?;
        let mut next = 0;
        let owner = row.get(..owner_alias.owner_lifetimes as usize)?.to_vec();
        next += owner.len();
        let mut inputs = Vec::new();
        for &ty in owner_alias.args {
            let n = self.slots(ty) as usize;
            inputs.push(row.get(next..next + n)?.to_vec());
            next += n;
        }
        let family = row
            .get(next..next + owner_alias.family_lifetimes as usize)?
            .to_vec();
        next += family.len();
        let mut family_inputs = Vec::new();
        for &ty in owner_alias.family_args {
            let n = self.slots(ty) as usize;
            family_inputs.push(row.get(next..next + n)?.to_vec());
            next += n;
        }
        if next != row.len() {
            return None;
        }
        let contract = self
            .sigs
            .regions
            .traits
            .get(owner_alias.trait_)?
            .families
            .iter()
            .find(|(name, _)| *name == owner_alias.name)?
            .1
            .clone();
        let args = owner_alias.template_args();
        let mut candidates = contract
            .output_projections
            .iter()
            .enumerate()
            .filter(|(_, p)| p.projection.alias.map_args(|ty| ty.subst(&args)) == alias);
        let Some((index, output)) = candidates.next() else {
            // A declared output bound can itself inherit an equality, as
            // when `Parts<'a>: Components<'a>` exposes `Iterator::Item`.
            // The owning lifetime comes from this family occurrence.
            if !outer_owner.is_empty()
                || !outer_family.is_empty()
                || alias.owner_lifetimes != 0
                || alias.family_lifetimes != 0
                || alias.args.len() != 1
                || arg_vars.len() != 1
                || self.caller_goals_in_progress.is_some()
            {
                return None;
            }
            let self_param = Ty::param(0, flux_intern::kw::SelfUpper);
            let header_alias = AliasTy {
                args: Ty::list(&[self_param]),
                ..alias
            };
            if !contract.output_traits.iter().any(|(bound, _)| {
                self.sigs
                    .traits
                    .get(bound.trait_)
                    .is_some_and(|declaration| {
                        declaration
                            .header_projections
                            .iter()
                            .any(|p| p.alias == header_alias)
                    })
            }) {
                return None;
            }
            let expected = self.normalize(Ty::alias(alias));
            if expected == Ty::alias(alias) || expected.has_error() {
                return None;
            }
            self.family_depth += 1;
            let result = (|| {
                let env = if self.body.owner.is_some() {
                    self.caller_region_goals()
                } else {
                    self.family_goals.clone()
                };
                let (_, goals) = self.proven_family_output(owner_alias, row, &env, 0)?;
                self.inherited_projection_from_goals(alias, expected, &goals)
            })();
            self.family_depth -= 1;
            return result;
        };
        if candidates.next().is_some() {
            return None;
        }
        let projection = &output.projection;
        let table = &output.regions;
        let (bound_trait, bound) = contract.output_traits.get(output.bound as usize)?;
        let binding = contract.output_projections[..index]
            .iter()
            .filter(|previous| previous.bound == output.bound)
            .count();
        let bound_family = bound
            .associated_inputs
            .get(binding)
            .map_or(&[][..], |row| row);
        if (bound_trait.trait_ != alias.trait_
            && (!bound.lifetimes.is_empty() || alias.args.len() != 1))
            || bound.lifetimes.len() != outer_owner.len()
            || alias.owner_lifetimes as usize != outer_owner.len()
            || alias.family_lifetimes as usize != outer_family.len()
            || bound_family.len() != outer_family.len()
            || (!outer_family.is_empty() && bound.bound != 0)
            || bound.args.iter().any(|row| !row.is_empty())
        {
            return None;
        }
        let lifetimes: Vec<_> = owner.iter().chain(&family).copied().collect();
        let types: Vec<_> = inputs.iter().chain(&family_inputs).cloned().collect();
        let fixed = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            _ => None,
        };
        let mut late = FxHashMap::default();
        let written = bound.lifetimes.iter().chain(bound_family);
        let actual = outer_owner.iter().chain(outer_family);
        for (&r, &actual) in written.zip(actual) {
            if let Region::Late(index) = r {
                if index >= bound.bound {
                    return None;
                }
                if let Some(previous) = late.insert(index, actual) {
                    self.equate(previous, actual, Category::CallArgument, self.call_range);
                }
            } else {
                self.equate(fixed(r)?, actual, Category::CallArgument, self.call_range);
            }
        }
        let mut map = |r| match r {
            Region::Late(index) => late.get(&index).copied(),
            r => fixed(r),
        };
        self.family_depth += 1;
        let result = self.instantiate_sig(projection.ty, table, &mut map, &args, &types);
        self.family_depth -= 1;
        result
    }
}

impl Cx<'_> {
    /// A unique blanket header can be selected on an abstract family, but its
    /// predicates are still proved below from the original caller contracts.
    pub(super) fn family_blanket_impl(
        &self,
        goal: flux_ty::Predicate,
    ) -> Option<(flux_hir::ImplId, Vec<Ty>)> {
        let TyKind::Alias(alias) = goal.self_ty.kind() else {
            return None;
        };
        if !flux_ty::regions::has_projection_inputs(self.items, alias) {
            return None;
        }
        let mut candidates = self
            .sigs
            .impl_index
            .impls_for(self.items, goal.trait_ref.trait_, goal.self_ty)
            .filter(|&id| matches!(self.sigs.impls[id].kind(), TyKind::Param(_)))
            .filter_map(|id| {
                flux_solve::traits::match_impl(self.items, self.sigs, id, goal)
                    .map(|args| (id, args))
            });
        let selected = candidates.next()?;
        candidates.next().is_none().then_some(selected)
    }
}
