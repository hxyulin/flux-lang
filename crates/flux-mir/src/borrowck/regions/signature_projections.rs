//! A selected signature projection must be well formed before its RHS is used.
use super::*;

pub(crate) fn check_signature_projection_requirements(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
) -> Vec<Diagnostic> {
    let mut diagnostics = check_trait_header_parameters(items, sigs, from.traits);
    for (function, data) in items.functions.iter().skip(from.functions as usize) {
        let Some(regions) = sigs.regions.fns.get(function) else {
            continue;
        };
        let Some(bound_selections) =
            flux_ty::regions::function_bound_projection_selections(items, sigs, function)
        else {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.sig_range,
                message: "cannot resolve projection inputs in trait bounds".into(),
            });
            continue;
        };
        if !bound_selections.is_empty()
            && let Some(error) =
                check_bound_projection_requirements(items, sigs, function, &bound_selections)
        {
            diagnostics.push(error);
            continue;
        }
        let signature = &sigs.fns[function];
        let selected_method = matches!(data.owner, Some(flux_hir::Owner::Impl(imp))
            if sigs.impl_traits.get(imp).is_some());
        let memberships = flux_solve::traits::predicates_of(items, sigs, function);
        let parameter_contract = memberships.iter().any(|p| {
            sigs.trait_predicates
                .get(p.trait_ref.trait_)
                .is_some_and(|p| !p.is_empty())
        });
        let selection_contract = !(regions.selected_inputs.iter().all(|row| row.is_empty())
            && (selected_method
                || signature
                    .params
                    .iter()
                    .chain([&signature.ret])
                    .all(|ty| !ty.has_aliases())));
        if !parameter_contract && !selection_contract {
            continue;
        }
        let body = Body::empty(Some(function));
        let requirements = Requirements::default();
        let mut cx = Cx::new(&body, items, sigs, &requirements);
        if !selection_contract
            && !memberships
                .iter()
                .any(|&p| !cx.lifetime_trait_parameters(p, 0).is_empty())
        {
            continue;
        }
        *cx.normalization.memberships_mut() = flux_solve::traits::elaborate(sigs, &memberships);
        cx.header_type_equalities();
        cx.new_universal("'static".into());
        let lifetimes: Vec<_> = (0..regions.names.len())
            .map(|i| cx.new_universal(format!("'{i}")))
            .collect();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        // These are the original explicit and signature-implied assumptions.
        // Selected impl prerequisites below are obligations, never new facts.
        for &bound in &regions.outlives {
            match bound {
                Outlives::Region(a, b) => {
                    if let (Some(a), Some(b)) = (map(a), map(b)) {
                        cx.known_pairs.push((a, b));
                    }
                }
                Outlives::Type(ty, b) => {
                    if let Some(b) = map(b) {
                        cx.known_types.push((ty, b));
                    }
                }
            }
        }
        cx.close_known();
        let mut complete = regions.selected_inputs.len() == signature.params.len() + 1
            || (regions.selected_inputs.is_empty()
                && signature
                    .params
                    .iter()
                    .chain([&signature.ret])
                    .all(|ty| !ty.has_aliases()));
        let mut projections = Vec::new();
        let mut bounds = Vec::new();
        if let Some(flux_hir::Owner::Impl(imp)) = data.owner
            && let Some(owner) = sigs.regions.impls.get(imp)
        {
            let count = sigs.impl_predicates.get(imp).map_or(0, |p| p.len());
            complete &= owner.bound_selfs.len() == count && owner.bound_traits.len() == count;
            bounds.extend(
                sigs.impl_predicates
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .copied()
                    .zip(owner.bound_selfs.iter().cloned())
                    .zip(owner.bound_traits.iter().cloned())
                    .map(|((predicate, row), traits)| (predicate, row, traits, owner.names.len())),
            );
            projections.extend(
                sigs.impl_projections
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .copied()
                    .zip(owner.projections.iter().cloned()),
            );
        }
        if let Some(flux_hir::Owner::Trait(owner)) = data.owner {
            let owner_count = sigs.regions.traits.get(owner).map_or(0, |r| r.names.len());
            complete &= owner_count == regions.owner as usize;
            if let Some((owner_lifetimes, (selfs, traits, equalities))) = lifetimes
                .get(..owner_count)
                .zip(flux_ty::regions::trait_bound_regions(items, sigs, owner))
            {
                for ((&predicate, row), bound) in sigs
                    .trait_predicates
                    .get(owner)
                    .into_iter()
                    .flatten()
                    .zip(selfs.iter())
                    .zip(traits.iter())
                {
                    bounds.push((predicate, row.clone(), bound.clone(), owner_lifetimes.len()));
                }
                projections.extend(
                    sigs.traits[owner]
                        .header_projections
                        .iter()
                        .copied()
                        .zip(equalities),
                );
            } else {
                complete = false;
            }
        }
        projections.extend(
            sigs.fn_projections
                .get(function)
                .into_iter()
                .flatten()
                .copied()
                .zip(regions.projections.iter().cloned()),
        );
        bounds.extend(
            sigs.fn_predicates
                .get(function)
                .into_iter()
                .flatten()
                .copied()
                .zip(regions.bound_selfs.iter().cloned())
                .zip(regions.bound_traits.iter().cloned())
                .map(|((predicate, row), traits)| (predicate, row, traits, lifetimes.len())),
        );
        let count = sigs.fn_predicates.get(function).map_or(0, |p| p.len());
        complete &= regions.bound_selfs.len() == count && regions.bound_traits.len() == count;
        // A written equality such as `T::Range = &'a [u8]` supplies the
        // region for another bound on `T::Range`. Install those concrete
        // rows before reconstructing the bound inputs.
        projections.retain(|(projection, table)| {
            if cx
                .env_projection_equalities
                .iter()
                .any(|scheme| scheme.alias == projection.alias)
            {
                return false;
            }
            if projection.ty.has_aliases()
                || flux_ty::regions::has_projection_inputs(items, projection.alias)
            {
                return true;
            }
            if let Some(row) = cx.instantiate_sig(projection.ty, table, &mut { map }, &[], &[]) {
                cx.env_regions.push((projection.alias, row));
                false
            } else {
                true
            }
        });
        let mut env = cx.caller_region_goals();
        let mut pending = Vec::new();
        // Establish every directly represented original assumption before
        // proving selections nested in another assumption's arguments.
        for (predicate, row, traits, count) in bounds {
            complete &= row.len() == flux_ty::regions::slots(items, predicate.self_ty)
                && traits.args.len() == predicate.trait_ref.args.len()
                && traits.lifetimes.len()
                    == items.traits[predicate.trait_ref.trait_]
                        .generics
                        .lifetimes
                        .len()
                && traits
                    .args
                    .iter()
                    .zip(predicate.trait_ref.args)
                    .all(|(row, &ty)| row.len() == flux_ty::regions::slots(items, ty));
            let goal = lifetimes.get(..count).and_then(|life| {
                cx.impl_region_goal_with_proof(predicate, &row, &traits, life, &[], &[], None, true)
            });
            if let Some(goal) = goal {
                complete &= cx.impl_super_goals(goal, &mut env, 0);
            } else {
                pending.push((predicate, row, traits, count));
            }
        }
        // Normalized assumptions are available to the value signature below,
        // but cannot retroactively justify another bound's input selection.
        let original = env.clone();
        for (predicate, row, traits, count) in pending {
            let goal = lifetimes.get(..count).and_then(|life| {
                cx.impl_region_goal_with_inputs(
                    predicate,
                    &row,
                    &traits,
                    life,
                    &[],
                    &[],
                    None,
                    true,
                    Some(&original),
                    None,
                )
            });
            match goal {
                Some(goal) => {
                    complete &= cx.impl_super_goals_with_inputs(goal, &mut env, 0, Some(&original));
                }
                None => complete = false,
            }
        }
        cx.close_known();
        for goal in &env {
            complete &= cx.trait_parameters_hold(goal, &env, 0) == Some(true);
        }
        cx.family_goals = env.clone();
        for (projection, table) in projections {
            if cx.is_fn_output(projection.alias)
                && table.iter().any(|region| matches!(region, Region::Late(_)))
            {
                complete &= ranked_callable_output_proven(
                    &mut cx, function, projection, &table, &lifetimes, &env,
                )
                .unwrap_or(false);
                continue;
            }
            if let Some(row) = cx.instantiate_sig(projection.ty, &table, &mut { map }, &[], &[]) {
                cx.env_regions.push((projection.alias, row));
            } else {
                complete = false;
            }
        }
        for ((&ty, selections), table) in signature
            .params
            .iter()
            .chain([&signature.ret])
            .zip(regions.selected_inputs.iter())
            .zip(regions.params.iter().chain([&regions.ret]))
        {
            complete &= selections.iter().all(|selection| {
                selection.lifetimes.len() == selection.alias.owner_lifetimes as usize
                    && selection.args.len() == selection.alias.args.len()
                    && selection
                        .args
                        .iter()
                        .zip(selection.alias.args)
                        .all(|(row, &arg)| row.len() == flux_ty::regions::slots(items, arg))
            });
            complete &= cx.associated_value_selections(
                ty,
                Some(table),
                selections,
                &lifetimes,
                &env,
                &mut FxHashMap::default(),
                0,
            );
        }
        cx.close_known();
        let solution = cx.solve(&Points::new(&body), &[], &[]);
        if !complete
            || !cx.errors.is_empty()
            || !cx.check_universal(&solution).is_empty()
            || !cx.check_type_tests(&solution).is_empty()
        {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.ret_range,
                message: "associated type projection requirements are not satisfied by the function declaration".into(),
            });
        }
    }
    diagnostics
}

/// A higher-ranked callback output is written in the binder of that bound's
/// inputs. Its projections must be well formed there, without installing
/// any of those lifetimes as a global output equality.
fn ranked_callable_output_proven(
    cx: &mut Cx<'_>,
    function: flux_hir::FunctionId,
    projection: flux_ty::Projection,
    table: &[Region],
    lifetimes: &[Var],
    env: &[ImplRegionGoal],
) -> Option<bool> {
    let regions = cx.sigs.regions.fns.get(function)?;
    let projections = cx.sigs.fn_projections.get(function)?;
    let mut matches = projections
        .iter()
        .zip(&regions.projections)
        .enumerate()
        .filter(|(_, (p, row))| **p == projection && row.as_ref() == table);
    let (index, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let bounds = cx
        .sigs
        .fn_predicates
        .get(function)?
        .iter()
        .copied()
        .zip(&regions.bound_selfs)
        .zip(&regions.bound_traits)
        .map(|((predicate, subject), rows)| (predicate, subject.as_ref(), rows.clone()))
        .collect::<Vec<_>>();
    let recipe = cx.declared_projection_input(
        &cx.items.functions[function].generics,
        projections,
        index,
        &bounds,
        cx.items.functions[function].sig_range,
    )?;
    let goal = cx.projection_input_goal(projection.alias, &recipe, lifetimes, &[], &[])?;
    let mut late = FxHashMap::default();
    for (row, vars) in std::iter::once(recipe.subject.as_ref())
        .chain(recipe.traits.args.iter().map(AsRef::as_ref))
        .zip(&goal.vars)
    {
        if row.len() != vars.len() {
            return None;
        }
        for (&region, &var) in row.iter().zip(vars) {
            if let Region::Late(index) = region
                && late
                    .insert(index, var)
                    .is_some_and(|previous| previous != var)
            {
                return None;
            }
        }
    }
    let mut scope = lifetimes.to_vec();
    let row = table
        .iter()
        .map(|&region| {
            let Region::Late(index) = region else {
                return Some(region);
            };
            let slot = scope.len() as u32;
            scope.push(*late.get(&index)?);
            Some(Region::Param(slot))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(cx.associated_value_selections(
        projection.ty,
        Some(&row),
        &[],
        &scope,
        env,
        &mut FxHashMap::default(),
        0,
    ))
}

/// A trait declaration can mention a region-sensitive supertrait argument
/// even when it declares no methods whose signatures would check that edge.
fn check_trait_header_parameters(
    items: &ItemTree,
    sigs: &Signatures,
    first: u32,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let body = Body::empty(None);
    let needs_parameters = |predicate: flux_ty::Predicate| {
        sigs.trait_predicates
            .get(predicate.trait_ref.trait_)
            .is_some_and(|p| !p.is_empty())
    };
    for (id, data) in items.traits.iter().skip(first as usize) {
        let Some(signature) = sigs.traits.get(id) else {
            continue;
        };
        let self_ty = Ty::param(0, flux_intern::kw::SelfUpper);
        let candidates = signature
            .supertraits
            .iter()
            .map(|edge| edge.with_self(self_ty));
        let bounds = sigs.trait_predicates.get(id).map_or(&[][..], |p| p);
        let requirements = Requirements::default();
        if !candidates
            .clone()
            .chain(bounds.iter().copied())
            .any(needs_parameters)
        {
            continue;
        }
        let mut cx = Cx::new(&body, items, sigs, &requirements);
        *cx.normalization.memberships_mut() = flux_solve::traits::elaborate(
            sigs,
            &flux_solve::traits::owner_predicates(items, sigs, Some(flux_hir::Owner::Trait(id))),
        );
        let needs_proof = |predicate| !cx.lifetime_trait_parameters(predicate, 0).is_empty();
        if !candidates.chain(bounds.iter().copied()).any(needs_proof) {
            continue;
        }
        let Some((metadata, header)) = sigs
            .regions
            .traits
            .get(id)
            .zip(flux_ty::regions::trait_bound_schemes(items, sigs, id))
        else {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.def_range,
                message: "cannot resolve trait header lifetime requirements".into(),
            });
            continue;
        };
        cx.new_universal("'static".into());
        let lifetimes: Vec<_> = (0..metadata.names.len())
            .map(|i| cx.new_universal(format!("'{i}")))
            .collect();
        let map = |r| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Late(_) | Region::Erased => None,
        };
        for &bound in &metadata.outlives {
            match bound {
                Outlives::Region(a, b) => {
                    if let Some(pair) = map(a).zip(map(b)) {
                        cx.known_pairs.push(pair);
                    }
                }
                Outlives::Type(ty, r) => {
                    if let Some(r) = map(r) {
                        cx.known_types.push((ty, r));
                    }
                }
            }
        }
        cx.close_known();
        // The declaration can form its own associated outputs with these
        // parameters. Keep that membership independent of pending edges.
        let self_membership = flux_solve::traits::trait_self_predicate(items, id);
        let mut env = vec![ImplRegionGoal {
            predicate: self_membership,
            lifetimes: lifetimes.clone(),
            vars: vec![Vec::new(); 1 + self_membership.trait_ref.args.len()],
            bound: Vec::new(),
        }];
        let mut pending = Vec::new();
        for (i, ((&predicate, subjects), traits)) in header
            .predicates
            .iter()
            .zip(&header.subjects)
            .zip(&header.traits)
            .enumerate()
        {
            if let Some(goal) =
                cx.impl_region_goal(predicate, subjects, traits, &lifetimes, &[], &[])
            {
                cx.impl_super_goals(goal, &mut env, 0);
            } else {
                pending.push(i);
            }
        }
        let original = env.clone();
        let mut complete = true;
        for i in pending {
            let predicate = header.predicates[i];
            let goal = cx.impl_region_goal_with_proof(
                predicate,
                &header.subjects[i],
                &header.traits[i],
                &lifetimes,
                &[],
                &[],
                Some((&original, 0)),
                false,
            );
            if let Some(goal) = goal {
                cx.impl_super_goals(goal, &mut env, 0);
            } else {
                complete &= cx.lifetime_trait_parameters(predicate, 0).is_empty();
            }
        }
        cx.family_goals.clone_from(&env);
        cx.close_known();
        complete &= env
            .iter()
            .all(|goal| cx.trait_parameters_hold(goal, &env, 0) == Some(true));
        let solution = cx.solve(&Points::new(&body), &[], &[]);
        if !complete
            || !cx.errors.is_empty()
            || !cx.check_universal(&solution).is_empty()
            || !cx.check_type_tests(&solution).is_empty()
        {
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range: data.def_range,
                message: "trait header argument lifetime requirements are not satisfied".into(),
            });
        }
    }
    diagnostics
}

/// Prove bound inputs before their normalized predicates become assumptions.
fn check_bound_projection_requirements(
    items: &ItemTree,
    sigs: &Signatures,
    function: flux_hir::FunctionId,
    bounds: &[flux_ty::regions::BoundProjectionSelections],
) -> Option<Diagnostic> {
    let data = &items.functions[function];
    let regions = sigs.regions.fns.get(function)?;
    let body = Body::empty(Some(function));
    let requirements = Requirements::default();
    let mut cx = Cx::new(&body, items, sigs, &requirements);
    let memberships = flux_solve::traits::predicates_of(items, sigs, function);
    *cx.normalization.memberships_mut() = flux_solve::traits::elaborate(sigs, &memberships);
    cx.new_universal("'static".into());
    let lifetimes: Vec<_> = (0..regions.names.len())
        .map(|i| cx.new_universal(format!("'{i}")))
        .collect();
    let map = |region| match region {
        Region::Static => Some(STATIC),
        Region::Param(i) => lifetimes.get(i as usize).copied(),
        Region::Late(_) | Region::Erased => None,
    };
    for &bound in &regions.outlives {
        match bound {
            Outlives::Region(a, b) => {
                if let (Some(a), Some(b)) = (map(a), map(b)) {
                    cx.known_pairs.push((a, b));
                }
            }
            Outlives::Type(ty, b) => {
                if let Some(b) = map(b) {
                    cx.known_types.push((ty, b));
                }
            }
        }
    }
    cx.close_known();
    let excluded: Vec<_> = bounds.iter().map(|b| b.predicate).collect();
    let env = cx.caller_region_goals_excluding(&excluded);
    let mut complete = true;
    for bound in bounds {
        let mut used = FxHashMap::default();
        for &ty in &bound.types {
            complete &= cx.associated_value_selections(
                ty,
                None,
                &bound.selections,
                &lifetimes,
                &env,
                &mut used,
                0,
            );
        }
    }
    cx.close_known();
    let solution = cx.solve(&Points::new(&body), &[], &[]);
    (!complete
        || !cx.errors.is_empty()
        || !cx.check_universal(&solution).is_empty()
        || !cx.check_type_tests(&solution).is_empty())
    .then(|| Diagnostic {
        file: data.loc.file,
        range: data.sig_range,
        message:
            "associated type projection requirements are not satisfied by the function declaration"
                .into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_trait_owner_rows_keep_the_method_owner_namespace() {
        let source = "trait Stream{type Out;}trait Append<'a,I:'a>where &'a I:Stream{fn append(x:&'a I)->Option<<&'a I as Stream>::Out>;}fn main(){}";
        let (_, root, hir) = flux_hir::lower_text("owner_rows.rs", source);
        assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
        let (sigs, _) = flux_ty::signatures_checked(&hir.items, true, None);
        let owner = hir
            .items
            .traits
            .iter()
            .find(|(_, data)| data.loc.file == root && data.name.as_str() == "Append")
            .unwrap()
            .0;
        let rows = flux_ty::regions::trait_bound_regions(&hir.items, &sigs, owner).unwrap();
        assert_eq!(&*rows.0[0], &[Region::Param(0)]);
        // This metadata control is independent of the existing admission gate
        // for this lifetime-bearing trait's associated-output signature.
        assert!(
            check_signature_projection_requirements(&hir.items, &sigs, hir.items.core).is_empty()
        );
    }
}
