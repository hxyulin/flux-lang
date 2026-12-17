//! Match a projected header only from independently bound selection inputs.
use super::*;
use flux_ty::regions::ProjectionSelection;

struct HeaderInputs<'a> {
    args: &'a [Ty],
    lifetimes: &'a [Option<Var>],
    type_rows: Vec<Vec<Var>>,
    env: &'a [ImplRegionGoal],
}

impl HeaderInputs<'_> {
    fn region(&self, region: Region) -> Option<Var> {
        match region {
            Region::Static => Some(STATIC),
            Region::Param(i) => self.lifetimes.get(i as usize).copied().flatten(),
            Region::Erased | Region::Late(_) => None,
        }
    }
}

/// A fresh parameter in each header slot matches any occurrence row.
fn independent_header_regions(regions: &flux_ty::regions::ImplRegions) -> bool {
    let mut parameters = FxHashSet::default();
    regions
        .self_ty
        .iter()
        .chain(regions.trait_lifetimes.iter())
        .chain(regions.trait_args.iter().flatten())
        .all(|region| {
            matches!(region, Region::Param(index)
                if (*index as usize) < regions.names.len() && parameters.insert(*index))
        })
}

impl Cx<'_> {
    /// Whether the header of `imp`, with `arguments` for its type parameters,
    /// matches whatever regions a type of that shape has. A parameter that
    /// the header names twice, as in `W<T, T>`, stands for the same regions in
    /// both places.
    pub(super) fn header_accepts_any_rows(&self, imp: flux_hir::ImplId, arguments: &[Ty]) -> bool {
        let Some(regions) = self.sigs.regions.impls.get(imp) else {
            return false;
        };
        if !independent_header_regions(regions) {
            return false;
        }
        let mut named = vec![false; arguments.len()];
        let mut pending: Vec<Ty> = (self.sigs.impls.get(imp).into_iter().copied())
            .chain(
                (self.sigs.impl_traits.get(imp).into_iter())
                    .flat_map(|trait_ref| trait_ref.args.iter().copied()),
            )
            .collect();
        while let Some(ty) = pending.pop() {
            if let TyKind::Param(param) = ty.kind()
                && let Some(named) = named.get_mut(param.index as usize)
                && std::mem::replace(named, true)
                && flux_ty::regions::slots(self.items, arguments[param.index as usize]) > 0
            {
                return false;
            }
            pending.extend(ty.children());
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn projected_header_rows(
        &mut self,
        pattern: Ty,
        table: &[Region],
        selections: &[ProjectionSelection],
        impl_args: &[Ty],
        binding: &ImplBinding,
        env: &[ImplRegionGoal],
        depth: u32,
    ) -> Option<(Ty, Vec<Var>)> {
        let type_rows = binding
            .types
            .iter()
            .zip(impl_args)
            .map(|(row, &ty)| match row {
                Some(row) => Some(row.clone()),
                None if self.slots(ty) == 0 => Some(Vec::new()),
                None => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let inputs = HeaderInputs {
            args: impl_args,
            lifetimes: &binding.lifetimes,
            type_rows,
            env,
        };
        let mut selections = selections.iter();
        let row = self.projected_header_type(pattern, table, &mut selections, &inputs, depth)?;
        let output = self.normalize(pattern.subst(impl_args));
        (selections.next().is_none() && row.len() == self.slots(output) as usize)
            .then_some((output, row))
    }

    fn projected_header_type(
        &mut self,
        pattern: Ty,
        table: &[Region],
        selections: &mut std::slice::Iter<'_, ProjectionSelection>,
        inputs: &HeaderInputs<'_>,
        depth: u32,
    ) -> Option<Vec<Var>> {
        if !pattern.has_aliases() {
            return self.instantiate_sig(
                pattern,
                table,
                &mut |region| inputs.region(region),
                inputs.args,
                &inputs.type_rows,
            );
        }
        if let TyKind::Alias(alias) = pattern.kind() {
            return self.projected_header_output(alias, table, selections.next()?, inputs, depth);
        }
        // Walk the saved occurrence in source order. Each projection's
        // selection inputs are proved before its output row is inserted.
        let own = match pattern.kind() {
            TyKind::Adt(adt, _) => self.items.structs[adt.strukt].generics.lifetimes.len(),
            TyKind::Ref(..) => 1,
            TyKind::RawPtr(..) | TyKind::Array(..) | TyKind::Slice(_) | TyKind::Tuple(_) => 0,
            _ => return None,
        };
        let (own, mut table) = table.split_at_checked(own)?;
        let mut row: Vec<_> = own
            .iter()
            .map(|&region| inputs.region(region))
            .collect::<Option<_>>()?;
        for child in pattern.children() {
            let (child_table, rest) = table.split_at_checked(self.slots(child) as usize)?;
            row.extend(self.projected_header_type(
                child,
                child_table,
                selections,
                inputs,
                depth,
            )?);
            table = rest;
        }
        table.is_empty().then_some(row)
    }

    fn projected_header_output(
        &mut self,
        alias: AliasTy,
        table: &[Region],
        selection: &ProjectionSelection,
        header: &HeaderInputs<'_>,
        depth: u32,
    ) -> Option<Vec<Var>> {
        if selection.alias != alias
            || selection.lifetimes.len() != alias.owner_lifetimes as usize
            || selection.args.len() != alias.args.len()
        {
            return None;
        }
        let map = |region| header.region(region);
        if alias.family_lifetimes != 0 || !alias.family_args.is_empty() {
            // A family's written row includes both its owner and the
            // arguments of the associated type. Rebuild the selection from
            // those inputs before comparing its output to the actual type.
            if !self.written_family_alias_proven(
                alias,
                table,
                &mut { map },
                header.args,
                &header.type_rows,
                header.env,
            ) {
                return None;
            }
            return self.instantiate_family(
                alias,
                table,
                &mut 0,
                &mut { map },
                header.args,
                &header.type_rows,
            );
        }
        if alias.args.iter().any(|arg| arg.has_aliases()) {
            return None;
        }
        let mut inputs = Vec::new();
        let mut input_rows = Vec::new();
        let owner = selection
            .lifetimes
            .iter()
            .copied()
            .map(map)
            .collect::<Option<Vec<_>>>()?;
        for (&ty, table) in alias.args.iter().zip(selection.args.iter()) {
            let row =
                self.instantiate_sig(ty, table, &mut { map }, header.args, &header.type_rows)?;
            let ty = self.normalize(ty.subst(header.args));
            if row.len() != self.slots(ty) as usize {
                return None;
            }
            inputs.push(ty);
            input_rows.push(row);
        }
        let instance = AliasTy {
            args: Ty::list(&inputs),
            ..alias
        };
        let goal = ImplRegionGoal {
            predicate: flux_ty::Predicate {
                self_ty: *inputs.first()?,
                trait_ref: flux_ty::TraitRef {
                    trait_: alias.trait_,
                    name: alias.trait_name,
                    args: &instance.args[1..],
                },
            },
            vars: input_rows.clone(),
            lifetimes: owner,
            bound: Vec::new(),
        };
        if !self.impl_prove_super(&goal, header.env, depth + 1) {
            return None;
        }
        let value = Ty::alias(instance);
        // An unchanged abstract output with no occurrence rows can remain
        // in the header while another projection in the same type resolves.
        if table.is_empty()
            && alias.owner_lifetimes == 0
            && input_rows.iter().all(Vec::is_empty)
            && self.slots(value) == 0
            && self.normalize(value) == value
        {
            return Some(Vec::new());
        }
        let output_rows = if alias.owner_lifetimes == 0 {
            self.normalize_regions(instance, &input_rows, depth + 1)
                .or_else(|| {
                    // A caller equality such as H::Message = M carries
                    // no region row when both sides have no region slots.
                    // Use it only after proving the original trait owner.
                    let function = self.body.owner?;
                    let output = self.normalize(Ty::alias(instance));
                    (input_rows.iter().all(Vec::is_empty)
                        && output != Ty::alias(instance)
                        && self.slots(output) == 0
                        && flux_solve::traits::caller_projections_of(
                            self.items, self.sigs, function,
                        )
                        .iter()
                        .any(|p| p.alias == instance && self.normalize(p.ty) == output))
                    .then(Vec::new)
                })?
        } else {
            // Retain the occurrence's owner binders while selecting the RHS;
            // erased normalization alone cannot recover these lifetimes.
            if !selection
                .lifetimes
                .iter()
                .chain(selection.args.iter().flatten())
                .eq(table)
            {
                return None;
            }
            self.instantiate_sig(
                Ty::alias(alias),
                table,
                &mut { map },
                header.args,
                &header.type_rows,
            )?
        };
        let output = self.normalize(value);
        (output != value && output_rows.len() == self.slots(output) as usize).then_some(output_rows)
    }
}
