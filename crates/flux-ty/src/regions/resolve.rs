//! Resolving the lifetimes of every signature, and the checks on them.

use super::*;
use std::borrow::Cow;

type Errors = Vec<(flux_hir::FileId, TextRange, String)>;

fn has_static_self_bound(bounds: &[Outlives<Region>]) -> bool {
    bounds.iter().any(|bound| {
        matches!(*bound, Outlives::Type(ty, Region::Static)
            if matches!(ty.kind(), TyKind::Param(p) if p.index == 0))
    })
}

/// A bound on a trait's abstract Self is inherited through its supertraits.
/// Follow only lifetimeless owners: the erased TraitRef does not represent
/// lifetime arguments on other supertrait edges. Static Self needs no such
/// substitution, and never follows bounds on a trait's other type arguments.
fn inherit_static_self(items: &ItemTree, sigs: &mut Signatures, from: flux_hir::ItemCounts) {
    let mut children = vec![Vec::new(); items.traits.len()];
    let mut requires_static = vec![false; items.traits.len()];
    let mut pending = Vec::new();
    for (id, data) in items.traits.iter() {
        if !data.generics.lifetimes.is_empty() {
            continue;
        }
        if sigs
            .regions
            .traits
            .get(id)
            .is_some_and(|r| has_static_self_bound(&r.outlives))
        {
            requires_static[id.index()] = true;
            pending.push(id);
        }
        if let Some(signature) = sigs.traits.get(id) {
            for parent in &signature.supertraits {
                if items.traits[parent.trait_].generics.lifetimes.is_empty() {
                    children[parent.trait_.index()].push(id);
                }
            }
        }
    }
    // Reverse edges let each static contract flow to its children once. An
    // unrelated chain needs only the graph construction, not ancestor walks.
    while let Some(parent) = pending.pop() {
        for &child in &children[parent.index()] {
            if !requires_static[child.index()] {
                requires_static[child.index()] = true;
                pending.push(child);
            }
        }
    }
    for (id, _) in items.traits.iter().skip(from.traits as usize) {
        if requires_static[id.index()]
            && let Some(regions) = sigs.regions.traits.get_mut(id)
            && !has_static_self_bound(&regions.outlives)
        {
            let self_ty = flux_solve::traits::trait_self_predicate(items, id).self_ty;
            let mut outlives = regions.outlives.to_vec();
            outlives.push(Outlives::Type(self_ty, Region::Static));
            regions.outlives = outlives.into();
        }
    }
}

/// Family-local binders are appended after owner lifetimes. The where clause
/// is a prerequisite at each projection occurrence, never a new caller assumption.
#[allow(clippy::too_many_arguments)]
fn family_contract(
    items: &ItemTree,
    sigs: &Signatures,
    module: ModuleId,
    owner: flux_hir::Owner,
    owner_names: &[LifetimeName],
    generics: &Generics,
    self_ty: Ty,
    self_regions: Option<&[Region]>,
    value: Option<(&TypeRef, Ty)>,
    output_bounds: &[LifetimeRef],
    output_traits: &[(&flux_hir::Bound, crate::TraitRef)],
    output_projections: &[(
        &flux_hir::AssocBinding,
        Option<&flux_hir::GenericArgs>,
        crate::Projection,
        u32,
    )],
    schema: Option<&crate::traits::AssociatedTypeSig>,
    errors: &mut Vec<(TextRange, String)>,
) -> FamilyRegions {
    for lifetime in &generics.lifetimes {
        if owner_names
            .iter()
            .any(|owner| owner.name == Some(lifetime.name))
        {
            errors.push((
                lifetime.range,
                "lifetime name shadows a lifetime already in scope".into(),
            ));
        }
    }
    let mut names = owner_names.to_vec();
    names.extend(own_names(generics));
    let type_names = crate::generic_names(items, Some(owner), generics);
    let constants = crate::generic_consts(items, module, Some(owner), generics);
    let mut predicates = flux_solve::traits::owner_predicates(items, sigs, Some(owner));
    if let Some(schema) = schema {
        predicates.extend(schema.predicates.iter().copied());
    }
    let predicates = flux_solve::traits::elaborate(sigs, &predicates);
    let mut walker = Walker::new(items, module, names.iter().map(|n| n.name).collect());
    walker.scope = TypeScope {
        self_ty: Some(self_ty),
        self_impl: owner.as_impl(),
        bounds: &predicates,
        generics: &type_names,
        consts: &constants,
        signature_of: Some("associated types"),
        ..TypeScope::default()
    };
    walker.self_regions = self_regions;
    if let Some(generics) = items.owner_generics(Some(owner)) {
        walker.add_projection_bounds(generics);
    }
    walker.add_projection_bounds(generics);
    match owner {
        flux_hir::Owner::Trait(id) => {
            walker.self_projection_owner = Some((
                id,
                (0..owner_names.len() as u32).map(Region::Param).collect(),
            ));
        }
        flux_hir::Owner::Impl(id) => {
            if let (Some(&tr), Some(r)) = (sigs.impl_traits.get(id), sigs.regions.impls.get(id)) {
                walker.set_impl_projection_owner(tr, &r.trait_lifetimes, &r.trait_args);
            }
        }
    }
    walker.elided = Elided::Missing(None);
    let mut outlives = Vec::new();
    for predicate in &generics.outlives {
        let a = walker.named(predicate.longer);
        let b = walker.named(predicate.shorter);
        if a != Region::Erased && b != Region::Erased {
            outlives.push(Outlives::Region(a, b));
        }
    }
    for predicate in &generics.type_outlives {
        let r = walker.named(predicate.lifetime);
        let ty = crate::resolve_type(
            items,
            module,
            &predicate.ty,
            walker.scope,
            predicate.ty_range,
            errors,
        );
        if has_projection_outlives_inputs(items, ty) {
            if r != Region::Erased
                && let TyKind::Alias(alias) = ty.kind()
            {
                let before = walker.errors.len();
                let row = walker.regions(&predicate.ty, ty);
                if walker.errors.len() == before
                    && projection_guarantees_outlives(items, sigs, alias, &row, r)
                {
                    continue;
                }
            }
            errors.push((
                predicate.ty_range,
                "associated family projection outlives subjects are not supported yet".into(),
            ));
            continue;
        }
        let row = walker.regions(&predicate.ty, ty);
        if r != Region::Erased {
            for a in stored_regions(items, ty, &row) {
                if a != Region::Erased && a != r {
                    outlives.push(Outlives::Region(a, r));
                }
            }
            outlives_params(items, sigs, ty, r, &mut outlives);
        }
    }
    let output_outlives = output_bounds
        .iter()
        .map(|&l| walker.named(l))
        .filter(|r| *r != Region::Erased)
        .collect();
    let output_trait_rows = output_traits
        .iter()
        .map(|(written, bound)| {
            let outer = enter_bound_binder(&mut walker, written);
            let mut lifetimes = Vec::new();
            walker.trait_lifetimes(&written.path, bound.trait_, false, &mut lifetimes);
            let args = written
                .path
                .args(written.path.segments.len().saturating_sub(1));
            let rows = bound
                .args
                .iter()
                .enumerate()
                .map(|(i, &ty)| {
                    args.and_then(|a| a.types.get(i)).map_or_else(
                        || {
                            // A default `Rhs = Self` on an output bound means
                            // this exact family occurrence, including its named
                            // owner and family binders, not erased lifetimes.
                            let self_default = sigs.trait_defaults.get(bound.trait_)
                                .and_then(|defaults| defaults.get(i)).copied().flatten()
                                .is_some_and(|default| matches!(default.kind(), TyKind::Param(p) if p.index == 0));
                            if self_default
                                && let TyKind::Alias(alias) = ty.kind()
                                && matches!(owner, flux_hir::Owner::Trait(id) if id == alias.trait_)
                                && alias.owner_lifetimes as usize == owner_names.len()
                                && alias.family_lifetimes as usize == generics.lifetimes.len()
                                && alias.template_args().iter().all(|&arg| slots(items, arg) == 0)
                            {
                                (0..owner_names.len() + generics.lifetimes.len())
                                    .map(|index| Region::Param(index as u32)).collect()
                            } else {
                                vec![Region::Erased; slots(items, ty)].into_boxed_slice()
                            }
                        },
                        |written| walker.regions(written, ty),
                    )
                })
                .collect();
            let associated_inputs = associated_binding_inputs(&mut walker, args);
            walker.late_names = outer;
            (
                *bound,
                TraitRefRegions {
                    associated_inputs,
                    bound: written.bound_lifetimes.len() as u32,
                    lifetimes: lifetimes.into(),
                    args: rows,
                },
            )
        })
        .collect();
    let output_projections = output_projections
        .iter()
        .map(|(written, args, projection, bound)| {
            let outer = enter_bound_binder(&mut walker, output_traits[*bound as usize].0);
            let regions = projection_regions(&mut walker, written, *args, projection);
            walker.late_names = outer;
            FamilyProjection {
                projection: *projection,
                regions,
                bound: *bound,
            }
        })
        .collect();
    walker.selections = Some(Vec::new());
    let row = value.map_or_else(Box::default, |(written, ty)| walker.regions(written, ty));
    let selections = walker.selections.take().unwrap_or_default().into();
    errors.append(&mut walker.errors);
    let (bound_selfs, bound_traits, projections) = schema.map_or_else(
        || (Box::default(), Box::default(), Box::default()),
        |schema| {
            bound_regions(
                items,
                module,
                generics,
                &names.iter().map(|n| n.name).collect::<Vec<_>>(),
                &type_names,
                &schema.predicates,
                &schema.projections,
                errors,
            )
        },
    );
    dedup(&mut outlives);
    FamilyRegions {
        names: names.into(),
        owner: owner_names.len() as u32,
        value: row,
        outlives: outlives.into(),
        output_outlives,
        output_traits: output_trait_rows,
        output_projections,
        bound_selfs,
        bound_traits,
        projections,
        selections,
    }
}

fn associated_binding_inputs(
    walker: &mut Walker<'_>,
    args: Option<&flux_hir::GenericArgs>,
) -> Box<[Box<[Region]>]> {
    let bindings = args.map_or(&[][..], |args| &args.bindings);
    if bindings.iter().all(|binding| {
        binding
            .args
            .as_ref()
            .is_none_or(|args| args.lifetimes.is_empty())
    }) {
        return Box::default();
    }
    bindings
        .iter()
        .map(|binding| {
            binding
                .args
                .as_ref()
                .into_iter()
                .flat_map(|args| &args.lifetimes)
                .map(|&lifetime| walker.named(lifetime))
                .collect()
        })
        .collect()
}

/// Reconstruct an associated output with type-only parameters.
pub(super) fn associated_output_contract(
    items: &ItemTree,
    sigs: &Signatures,
    owner: flux_hir::TraitId,
    name: Symbol,
) -> Option<(FamilyRegions, Vec<crate::TraitRef>, Vec<crate::Projection>)> {
    let data = &items.traits[owner];
    let family = data.types.iter().find(|f| f.name == name)?;
    let schema = sigs
        .traits
        .get(owner)?
        .families
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, schema)| schema)?;
    if schema.owner_params != 1 + data.generics.params.len() as u32
        || schema.lifetimes != 0
        || schema.params.len() != family.generics.params.len()
        || schema.params.iter().any(Option::is_some)
        || !schema.projections.is_empty()
    {
        return None;
    }

    if !family.generics.lifetimes.is_empty()
        || family.generics.params.iter().any(|param| param.is_const() || param.default.is_some())
        || !family.generics.outlives.is_empty()
        || family.generics.type_outlives.iter().any(|bound| {
            !matches!(&bound.ty, TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper))
        })
    {
        return None;
    }
    let owner_names: Vec<_> = own_names(&data.generics).collect();
    let names = crate::generic_names(items, Some(flux_hir::Owner::Trait(owner)), &family.generics);
    let self_ty = Ty::param(0, kw::SelfUpper);
    let predicate = flux_solve::traits::trait_self_predicate(items, owner);
    let bounds =
        flux_solve::traits::owner_predicates(items, sigs, Some(flux_hir::Owner::Trait(owner)));
    let unsized_params =
        flux_solve::unsized_params(items, Some(flux_hir::Owner::Trait(owner)), &family.generics);
    let scope = TypeScope {
        self_ty: Some(self_ty),
        generics: &names,
        bounds: &bounds,
        unsized_params: &unsized_params,
        defaults: Some(&sigs.trait_defaults),
        struct_fields: Some(&sigs.structs),
        ..TypeScope::default()
    };
    let mut errors = Vec::new();
    let prerequisites = crate::resolve_predicates(
        items,
        sigs,
        data.loc.module,
        &family.generics,
        scope,
        &mut errors,
    );
    if prerequisites.predicates.as_slice() != schema.predicates.as_ref()
        || !prerequisites.projections.is_empty()
    {
        return None;
    }
    let environment = flux_solve::traits::elaborate(
        sigs,
        &bounds
            .iter()
            .chain(&prerequisites.predicates)
            .copied()
            .collect::<Vec<_>>(),
    );
    let scope = TypeScope {
        bounds: &environment,
        in_associated_output_bound: true,
        ..scope
    };
    let mut alias = flux_solve::traits::alias_of(items, predicate.trait_ref, self_ty, name);
    let family_args: Vec<_> = family
        .generics
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| Ty::param(schema.owner_params + index as u32, param.name))
        .collect();
    alias.family_args = Ty::list(&family_args);
    let alias = Ty::alias(alias);
    let mut traits = Vec::new();
    let mut projections = Vec::new();
    for bound in &family.bounds {
        let (target, implied) =
            crate::traits::resolve_bound(items, data.loc.module, bound, alias, scope, &mut errors)?;
        let args = bound.path.args(bound.path.segments.len().saturating_sub(1));
        let bindings = args.map_or(&[][..], |a| &a.bindings);
        if bindings.len() != implied.len() {
            return None;
        }
        let index = traits.len() as u32;
        traits.push((bound, target));
        projections.extend(
            bindings
                .iter()
                .zip(implied)
                .map(|(binding, projection)| (binding, args, projection, index)),
        );
    }
    let mut contract = family_contract(
        items,
        sigs,
        data.loc.module,
        flux_hir::Owner::Trait(owner),
        &owner_names,
        &family.generics,
        self_ty,
        None,
        None,
        &family.lifetime_bounds,
        &traits,
        &projections,
        Some(schema),
        &mut errors,
    );
    add_implicit_family_sized(items, sigs, family, &mut contract);
    errors.is_empty().then(|| {
        (
            contract,
            traits.into_iter().map(|(_, t)| t).collect(),
            projections.into_iter().map(|(_, _, p, _)| p).collect(),
        )
    })
}

fn add_implicit_family_sized(
    items: &ItemTree,
    sigs: &Signatures,
    family: &flux_hir::TraitType,
    contract: &mut FamilyRegions,
) {
    if let Some(sized) = sigs.builtins.sized
        && !family.maybe_unsized
        && (!family.generics.lifetimes.is_empty() || !family.generics.params.is_empty())
        && !contract
            .output_traits
            .iter()
            .any(|(bound, _)| bound.trait_ == sized)
    {
        let bound = crate::TraitRef {
            trait_: sized,
            name: items.traits[sized].name,
            args: &[],
        };
        let mut traits = std::mem::take(&mut contract.output_traits).into_vec();
        traits.push((bound, TraitRefRegions::default()));
        contract.output_traits = traits.into();
    }
}

fn resolve_trait_families(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    for (id, data) in items.traits.iter().skip(from.traits as usize) {
        let owner_names = sigs.regions.traits.get(id).map_or(&[][..], |r| &r.names);
        let mut list = Vec::new();
        let families = data.types.iter().map(|family| {
            let schema=sigs.traits.get(id).and_then(|t|t.families.iter().find(|(n,_)|*n==family.name)).map(|(_,s)|s);
            let resolved:Vec<_>=sigs.traits.get(id).into_iter().flat_map(|t|t.type_bounds.iter()).filter(|(name,_)|*name==family.name).map(|(_,bound)|*bound).collect();
            let output:Vec<_>=family.bounds.iter().zip(resolved).collect();
            let implied:Vec<_>=sigs.traits.get(id).into_iter().flat_map(|t|t.implied.iter()).filter(|p|matches!(p.alias.args.first().map(|t|t.kind()),Some(TyKind::Alias(alias))if alias.trait_==id && alias.name==family.name)).copied().collect();
            let bindings=family.bounds.iter().enumerate().flat_map(|(index,b)| {let args=b.path.args(b.path.segments.len().saturating_sub(1));args.into_iter().flat_map(move |args|args.bindings.iter().map(move |binding|(binding,Some(args),index as u32)))});
            // Failed output bounds compact the resolved list. Source indices no
            // longer identify its binders; diagnostics already explain the failure.
            let projections:Vec<_>=if output.len() == family.bounds.len() {
                bindings.zip(implied).map(|((binding,args,index),projection)|(binding,args,projection,index)).collect()
            } else { Vec::new() };
            let mut contract = family_contract(items,sigs,data.loc.module,flux_hir::Owner::Trait(id),owner_names,&family.generics,Ty::param(0,kw::SelfUpper),None,None,&family.lifetime_bounds,&output,&projections,schema,&mut list);
            add_implicit_family_sized(items, sigs, family, &mut contract);
            (family.name, contract)
        }).collect();
        sigs.regions.traits.get_mut(id).unwrap().families = families;
        errors.extend(list.into_iter().map(|(r, m)| (data.loc.file, r, m)));
    }
}

fn resolve_impl_families(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    for (id, data) in items.impls.iter().skip(from.impls as usize) {
        let Some(owner) = sigs.regions.impls.get(id) else {
            continue;
        };
        let mut list = Vec::new();
        let families = data
            .types
            .iter()
            .map(|family| {
                let ty = flux_solve::traits::impl_type(sigs, id, family.name).unwrap_or(Ty::ERROR);
                let schema = sigs
                    .impl_families
                    .get(id)
                    .and_then(|f| f.iter().find(|(n, _)| *n == family.name))
                    .map(|(_, s)| s);
                (
                    family.name,
                    family_contract(
                        items,
                        sigs,
                        data.module,
                        flux_hir::Owner::Impl(id),
                        &owner.names,
                        &family.generics,
                        sigs.impls[id],
                        Some(&owner.self_ty),
                        Some((&family.ty, ty)),
                        &[],
                        &[],
                        &[],
                        schema,
                        &mut list,
                    ),
                )
            })
            .collect();
        sigs.regions.impls.get_mut(id).unwrap().families = families;
        errors.extend(list.into_iter().map(|(r, m)| (data.file, r, m)));
    }
}

/// Merely writing a family equality must satisfy the family's prerequisites,
/// even in an unused declaration whose RHS has no reference slots.
fn check_family_equality_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    let mut check = |file,
                     range,
                     projections: &[crate::Projection],
                     assumptions: &[Outlives<Region>]| {
        for projection in projections
            .iter()
            .filter(|p| !p.alias.family_args.is_empty())
        {
            let alias = projection.alias;
            let Some((_, family)) = sigs
                .regions
                .traits
                .get(alias.trait_)
                .and_then(|t| t.families.iter().find(|(name, _)| *name == alias.name))
            else {
                continue;
            };
            let args = alias.template_args();
            for requirement in &family.outlives {
                let valid = match *requirement {
                    Outlives::Region(a, b) => outlives_known(Outlives::Region(a, b), assumptions),
                    Outlives::Type(ty, b) => {
                        let ty = flux_solve::traits::normalize(items, sigs, &[], ty.subst(&args));
                        outlives_type_components(items, sigs, ty)
                            .into_iter()
                            .all(|component| {
                                outlives_known(Outlives::Type(component, b), assumptions)
                            })
                    }
                };
                if !valid {
                    errors.push((
                        file,
                        range,
                        "associated family equality lifetime prerequisites are not satisfied"
                            .into(),
                    ));
                    break;
                }
            }
        }
    };
    for (id, data) in items.functions.iter().skip(from.functions as usize) {
        if let (Some(projections), Some(regions)) =
            (sigs.fn_projections.get(id), sigs.regions.fns.get(id))
        {
            check(
                data.loc.file,
                data.sig_range,
                projections,
                &regions.outlives,
            );
        }
    }
    for (id, data) in items.structs.iter().skip(from.structs as usize) {
        if let (Some(projections), Some(regions)) = (
            sigs.struct_projections.get(id),
            sigs.regions.structs.get(id),
        ) {
            check(
                data.loc.file,
                data.def_range,
                projections,
                &regions.outlives,
            );
        }
    }
    for (id, data) in items.impls.iter().skip(from.impls as usize) {
        if let (Some(projections), Some(regions)) =
            (sigs.impl_projections.get(id), sigs.regions.impls.get(id))
        {
            check(data.file, data.def_range, projections, &regions.outlives);
        }
    }
    for (id, data) in items.traits.iter().skip(from.traits as usize) {
        if let (Some(signature), Some(regions)) = (sigs.traits.get(id), sigs.regions.traits.get(id))
        {
            check(
                data.loc.file,
                data.def_range,
                &signature.header_projections,
                &regions.outlives,
            );
        }
    }
}

/// Infer the bounds a family requires between its parameters, from what each
/// method that mentions it knows about the arguments of that occurrence. Rust
/// takes the intersection, so a use with no such guarantee cannot force a
/// stronger bound onto an otherwise general family.
fn check_required_family_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    fn visit<'r>(
        items: &ItemTree,
        ty: Ty,
        row: &'r [Region],
        out: &mut Vec<(crate::AliasTy, SplitRow<'r, Region>)>,
    ) {
        let Some(parts) = split_row(items, ty, row) else {
            return;
        };
        match ty.kind() {
            TyKind::Alias(alias) => out.push((alias, parts)),
            TyKind::FnPtr(_) => {}
            _ => {
                for (ty, row) in parts.1 {
                    visit(items, ty, row, out);
                }
            }
        }
    }
    for (id, data) in items.traits.iter().skip(from.traits as usize) {
        for family in &data.types {
            if family.generics.lifetimes.is_empty() && family.generics.params.is_empty() {
                continue;
            }
            let names =
                crate::generic_names(items, Some(flux_hir::Owner::Trait(id)), &family.generics);
            let Some(owner) = sigs.regions.traits.get(id) else {
                continue;
            };
            // Where the family occurs: methods, and bounds on the trait's
            // associated types, each with what is known to hold there.
            let methods = data.functions.iter().filter_map(|&function| {
                let (signature, regions) =
                    (sigs.fns.get(function)?, sigs.regions.fns.get(function)?);
                let mut occurrences = Vec::new();
                for (&ty, row) in signature
                    .params
                    .iter()
                    .zip(regions.params.iter())
                    .chain([(&signature.ret, &regions.ret)])
                {
                    visit(items, ty, row, &mut occurrences);
                }
                Some((occurrences, regions.outlives.to_vec()))
            });
            let outputs = owner.families.iter().map(|(_, declared)| {
                let mut occurrences = Vec::new();
                for (ty, row) in declared
                    .output_traits
                    .iter()
                    .flat_map(|(bound, regions)| bound.args.iter().zip(&regions.args))
                    .chain(
                        declared
                            .output_projections
                            .iter()
                            .map(|p| (&p.projection.ty, &p.regions)),
                    )
                {
                    visit(items, *ty, row, &mut occurrences);
                }
                (occurrences, [&*owner.outlives, &declared.outlives].concat())
            });
            let mut required: Option<Vec<Outlives<Region>>> = None;
            for (mut occurrences, known) in methods.chain(outputs) {
                // One item's occurrences together provide its bounds.
                occurrences.retain(|(alias, _)| alias.trait_ == id && alias.name == family.name);
                if occurrences.is_empty() {
                    continue;
                }
                let mut bounds = Vec::new();
                let mut lifetimes = Vec::new();
                let mut types = Vec::new();
                for (_, (own, args)) in &occurrences {
                    lifetimes.extend(own.iter().zip(0..).map(|(&r, i)| (r, Region::Param(i))));
                    types.extend(args.iter().zip(0..).map(|(&(ty, row), i)| {
                        let param = Ty::param(i, names[i as usize]);
                        (ty, stored_regions(items, ty, row), param)
                    }));
                }
                for &(region, param) in &lifetimes {
                    if !matches!(region, Region::Param(_)) {
                        continue;
                    }
                    let outlives = |r| {
                        r != Region::Erased && outlives_known(Outlives::Region(r, region), &known)
                    };
                    for (ty, row, own) in &types {
                        if row.iter().all(|&r| outlives(r))
                            && outlives_type_components(items, sigs, *ty)
                                .into_iter()
                                .all(|ty| outlives_known(Outlives::Type(ty, region), &known))
                        {
                            bounds.push(Outlives::Type(*own, param));
                        }
                    }
                    for &(longer, own) in &lifetimes {
                        if longer != Region::Static && longer != region && outlives(longer) {
                            bounds.push(Outlives::Region(own, param));
                        }
                    }
                }
                match &mut required {
                    Some(old) => old.retain(|bound| bounds.contains(bound)),
                    None => required = Some(bounds),
                }
            }
            let Some(mut required) = required else {
                continue;
            };
            let Some((_, contract)) = owner.families.iter().find(|(name, _)| *name == family.name)
            else {
                continue;
            };
            let mut assumptions = [&*owner.outlives, &contract.outlives].concat();
            // `T: Tr` is enough where `Tr: 'static`.
            assume_trait_method_outlives(items, sigs, id, &mut assumptions);
            if let Some((_, schema)) = sigs.traits[id]
                .families
                .iter()
                .find(|(name, _)| *name == family.name)
            {
                assume_bound_self_outlives(
                    items,
                    sigs,
                    &schema.predicates,
                    &contract.bound_traits,
                    &mut assumptions,
                );
            }
            dedup(&mut required);
            required.retain(|&bound| !outlives_known(bound, &assumptions));
            if !required.is_empty() {
                errors.push((
                    data.loc.file,
                    family.name_range,
                    format!(
                        "missing required bound{} on `{}`",
                        if required.len() == 1 { "" } else { "s" },
                        family.name
                    ),
                ));
            }
        }
    }
}

/// Reconstruct every direct trait edge in the same order as TraitSig. Bound
/// lifetimes stay local to the edge rather than becoming owner parameters.
fn resolve_supertrait_regions(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    for (id, data) in items.traits.iter().skip(from.traits as usize) {
        let Some(signature) = sigs.traits.get(id) else {
            continue;
        };
        let self_ty = Ty::param(0, kw::SelfUpper);
        let mut written = data
            .supertraits
            .iter()
            .cloned()
            .map(|bound| flux_hir::WherePredicate {
                ty: TypeRef::Path(Path::single(kw::SelfUpper)),
                ty_range: bound.range,
                bound,
            })
            .collect::<Vec<_>>();
        let names = crate::generic_names(
            items,
            Some(flux_hir::Owner::Trait(id)),
            &Generics::default(),
        );
        let scope = TypeScope {
            self_ty: Some(self_ty),
            generics: &names,
            ..TypeScope::default()
        };
        for predicate in &data.generics.predicates {
            let mut scratch = Vec::new();
            if crate::resolve_type(
                items,
                data.loc.module,
                &predicate.ty,
                scope,
                predicate.ty_range,
                &mut scratch,
            ) == self_ty
            {
                written.push(predicate.clone());
            }
        }
        let predicates = signature
            .supertraits
            .iter()
            .map(|tr| tr.with_self(self_ty))
            .collect::<Vec<_>>();
        let owner = sigs.regions.traits[id]
            .names
            .iter()
            .map(|n| n.name)
            .collect::<Vec<_>>();
        let schema = Generics {
            predicates: written.into(),
            ..Generics::default()
        };
        let mut local = Vec::new();
        let bounds =
            flux_solve::traits::owner_predicates(items, sigs, Some(flux_hir::Owner::Trait(id)));
        let mut walker = Walker::new(items, data.loc.module, owner);
        walker.scope = TypeScope {
            generics: &names,
            bounds: &bounds,
            ..TypeScope::default()
        };
        walker.add_projection_bounds(&data.generics);
        let (_, tables, _) = bound_regions_with_walker(
            items,
            &schema,
            &predicates,
            &[],
            &mut local,
            &mut walker,
            None,
        );
        if tables.len() != predicates.len() {
            local.push((
                data.def_range,
                "supertrait region metadata is unavailable".into(),
            ));
        }
        errors.extend(
            local
                .into_iter()
                .map(|(range, message)| (data.loc.file, range, message)),
        );
        if let Some(regions) = sigs.regions.traits.get_mut(id) {
            regions.supertraits = tables;
        }
    }
}

/// The slots of each of a list of types.
type Tables = Box<[Box<[Region]>]>;

/// Resolves the lifetimes of the signatures of `items` from `from` on,
/// whose types `sigs` has, into `sigs.regions`, reporting what is wrong
/// with them.
pub(crate) fn resolve_regions(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    reported: &mut Vec<flux_hir::Diagnostic>,
) {
    let mut errors: Errors = Vec::new();
    let push = |errors: &mut Errors, file, mut list: Vec<(TextRange, String)>| {
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (file, r, m)));
    };
    // Resolve owner regions before the declaration admission query runs.
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let mut list = Vec::new();
        check_bounds(
            items,
            t.loc.module,
            &t.generics,
            std::iter::empty(),
            items.is_core(t.loc.module),
            !t.generics.lifetimes.is_empty() || method_checked_projection_arguments(t),
            &mut list,
        );
        // Direct supertraits have occurrence rows even when their owner
        // declares no lifetime parameters or methods.
        check_bounds(
            items,
            t.loc.module,
            &Generics::default(),
            t.supertraits.iter(),
            items.is_core(t.loc.module),
            true,
            &mut list,
        );
        for ty in &t.types {
            check_bounds(
                items,
                t.loc.module,
                &Generics::default(),
                ty.bounds.iter(),
                items.is_core(t.loc.module),
                true,
                &mut list,
            );
        }
        let names: Box<[LifetimeName]> = own_names(&t.generics).collect();
        let named: Vec<Option<Symbol>> = names.iter().map(|n| n.name).collect();
        let generics = crate::generic_names(
            items,
            Some(flux_hir::Owner::Trait(id)),
            &Generics::default(),
        );
        let mut outlives = Vec::new();
        bounds_outlives(
            items,
            sigs,
            t.loc.module,
            &t.generics,
            &named,
            TypeScope {
                generics: &generics,
                self_ty: Some(Ty::param(0, kw::SelfUpper)),
                ..TypeScope::default()
            },
            None,
            &mut outlives,
            None,
            &mut list,
        );
        dedup(&mut outlives);
        sigs.regions.traits.insert(
            id,
            TraitRegions {
                supertraits: Box::default(),
                names,
                outlives: outlives.into(),
                families: Box::default(),
            },
        );
        push(&mut errors, t.loc.file, list);
    }
    resolve_supertrait_regions(items, sigs, from, &mut errors);
    resolve_trait_families(items, sigs, from, &mut errors);
    inherit_static_self(items, sigs, from);
    structs(items, sigs, from, &mut errors);
    impls(items, sigs, from, &mut errors);
    resolve_impl_families(items, sigs, from, &mut errors);
    check_impl_header_wf(items, sigs, from, &mut errors);
    check_impl_types(items, sigs, from, &mut errors);
    // Concrete field projections can only map their occurrence regions once
    // the selected impl's header and associated value tables exist.
    structs_selected(items, sigs, from, &mut errors);
    functions(items, sigs, from, &mut errors);
    check_required_family_bounds(items, sigs, from, &mut errors);
    check_family_equality_outlives(items, sigs, from, &mut errors);
    // Constants and statics: elided lifetimes are `'static`.
    for (id, konst) in items.consts.iter().skip(from.consts as usize) {
        let Some(&ty) = sigs.consts.get(id) else {
            continue;
        };
        let impl_regions = konst
            .owner
            .and_then(flux_hir::Owner::as_impl)
            .and_then(|imp| sigs.regions.impls.get(imp));
        let names: Vec<Option<Symbol>> = match konst.owner {
            Some(flux_hir::Owner::Impl(_)) => {
                impl_regions.map_or(Vec::new(), |r| r.names.iter().map(|n| n.name).collect())
            }
            Some(flux_hir::Owner::Trait(owner)) => sigs
                .regions
                .traits
                .get(owner)
                .map_or(Vec::new(), |r| r.names.iter().map(|n| n.name).collect()),
            _ => Vec::new(),
        };
        let mut walker = Walker::new(items, konst.loc.module, names);
        walker.scope.defaults = Some(&sigs.trait_defaults);
        walker.elided = Elided::Is(Region::Static);
        walker.self_regions = impl_regions.map(|regions| regions.self_ty.as_ref());
        let regions = walker.regions(&konst.ty, ty);
        push(
            &mut errors,
            konst.loc.file,
            std::mem::take(&mut walker.errors),
        );
        sigs.regions.consts.insert(id, regions);
    }
    // Type aliases: their own errors.
    for (id, alias) in items.type_aliases.iter().skip(from.type_aliases as usize) {
        let mut list = Vec::new();
        alias_regions(items, id, Some(&sigs.trait_defaults), &mut list);
        push(&mut errors, alias.loc.file, list);
    }
    reported.extend(
        errors
            .into_iter()
            .map(|(file, range, message)| flux_hir::Diagnostic {
                file,
                range,
                message,
            }),
    );
}

/// Structs' and enums' fields, variances and what their parameters
/// outlive.
fn structs(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    let from = from.structs as usize;
    for (id, s) in items.structs.iter().skip(from) {
        let names: Vec<Option<Symbol>> =
            s.generics.lifetimes.iter().map(|l| Some(l.name)).collect();
        let identity: Vec<Region> = (0..names.len() as u32).map(Region::Param).collect();
        let generics: Vec<Symbol> = s.generics.params.iter().map(|p| p.name).collect();
        let mut walker = Walker::new(items, s.loc.module, names);
        walker.self_regions = Some(&identity);
        walker.scope = TypeScope {
            generics: &generics,
            defaults: Some(&sigs.trait_defaults),
            signature_of: Some("structs"),
            ..TypeScope::default()
        };
        walker.add_projection_bounds(&s.generics);
        walker.elided = Elided::Missing(None);
        let fields: Box<[Box<[Region]>]> = crate::all_fields(s)
            .zip(sigs.structs[id].iter())
            .map(|(f, &ty)| walker.regions(&f.ty, ty))
            .collect();
        let mut list = std::mem::take(&mut walker.errors);
        check_bounds(
            items,
            s.loc.module,
            &s.generics,
            std::iter::empty(),
            items.is_core(s.loc.module),
            true,
            &mut list,
        );
        let names: Vec<_> = s.generics.lifetimes.iter().map(|l| Some(l.name)).collect();
        let (bound_selfs, bound_traits, projections) = bound_regions(
            items,
            s.loc.module,
            &s.generics,
            &names,
            &generics,
            sigs.struct_predicates.get(id).map_or(&[][..], |p| p),
            sigs.struct_projections.get(id).map_or(&[][..], |p| p),
            &mut list,
        );
        let fixed = fixed_family_equalities(
            &s.generics,
            sigs.struct_projections
                .get(id)
                .map_or(&[][..], |projections| projections),
            &bound_traits,
        );
        if !fixed.is_empty() {
            let assumptions = fixed_family_outlives(&s.generics, &names);
            for ((field, &ty), row) in crate::all_fields(s)
                .zip(sigs.structs[id].iter())
                .zip(&fields)
            {
                if !fixed_family_occurrences(items, ty, row, &fixed, &assumptions) {
                    list.push((
                        field.range,
                        "associated family arguments do not match the equality bound".into(),
                    ));
                }
            }
        }
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (s.loc.file, r, m)));
        let count = s.generics.lifetimes.len() + s.generics.params.len();
        sigs.regions.structs.insert(
            id,
            StructRegions {
                selected_inputs: Box::default(),
                bound_selfs,
                bound_traits,
                projections,
                lifetimes: s.generics.lifetimes.len() as u32,
                fields,
                // Mutation through a shared reference makes the payload
                // invariant, despite storing `T` directly in these core types.
                variances: if flux_solve::is_lang_struct(items, id, "unsafe_cell")
                    || flux_solve::is_lang_struct(items, id, "cell")
                    || flux_solve::is_lang_struct(items, id, "ref_cell")
                {
                    vec![Variance::Invariant; count].into()
                } else if flux_solve::is_lang_struct(items, id, "phantom_data") {
                    // `PhantomData<T>` acts as if it held a `T`.
                    vec![Variance::Covariant; count].into()
                } else {
                    vec![Variance::Bivariant; count].into()
                },
                outlives: Box::default(),
            },
        );
    }
    struct_variances(items, sigs, from);
    struct_outlives(items, sigs, from, errors);
    for (id, data) in items.structs.iter().skip(from) {
        let metadata = &sigs.regions.structs[id];
        let mut assumptions = metadata.outlives.to_vec();
        let mut list = Vec::new();
        check_bound_wf(
            items,
            sigs,
            &data.generics,
            sigs.struct_predicates.get(id).map_or(&[][..], |p| p),
            None,
            &metadata.bound_selfs,
            &metadata.bound_traits,
            &mut assumptions,
            &mut list,
        );
        errors.extend(list.into_iter().map(|(r, m)| (data.loc.file, r, m)));
    }
}

fn structs_selected(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    let start = from.structs as usize;
    let mut changed = false;
    for (id, s) in items.structs.iter().skip(start) {
        let old = sigs.structs[id];
        let fields = Ty::list(
            &crate::all_fields(s)
                .zip(old)
                .map(|(field, &ty)| super::selected::field_type(items, sigs, &field.ty, ty))
                .collect::<Vec<_>>(),
        );
        if fields == old {
            continue;
        }
        let names: Vec<_> = s.generics.lifetimes.iter().map(|l| Some(l.name)).collect();
        let identity: Vec<_> = (0..s.generics.lifetimes.len() as u32)
            .map(Region::Param)
            .collect();
        let generics: Vec<_> = s.generics.params.iter().map(|p| p.name).collect();
        let consts = crate::generic_consts(items, s.loc.module, None, &s.generics);
        let bounds = sigs.struct_predicates.get(id).map_or(&[][..], |p| p);
        let unsized_params = flux_solve::unsized_params(items, None, &s.generics);
        let scope = TypeScope {
            self_ty: Some(Ty::adt(id, s.name, &crate::params_of(&s.generics, 0))),
            generics: &generics,
            consts: &consts,
            bounds,
            unsized_params: &unsized_params,
            ..TypeScope::default()
        };
        // Field selections can use explicit header bounds. Inferring these
        // assumptions from the fields would let a projection justify itself.
        let mut outlives = Vec::new();
        bounds_outlives(
            items,
            sigs,
            s.loc.module,
            &s.generics,
            &names,
            scope,
            Some(&identity),
            &mut outlives,
            None,
            &mut Vec::new(),
        );
        let mut walker = Walker::new(items, s.loc.module, names);
        walker.signatures = Some(sigs);
        walker.self_regions = Some(&identity);
        walker.scope = scope;
        walker.caller_outlives = &outlives;
        walker.elided = Elided::Missing(None);
        let rows = crate::all_fields(s)
            .zip(fields)
            .map(|(field, &ty)| walker.regions(&field.ty, ty))
            .collect();
        errors.extend(
            walker
                .errors
                .into_iter()
                .map(|(range, message)| (s.loc.file, range, message)),
        );
        let mut metadata = sigs.regions.structs[id].clone();
        metadata.fields = rows;
        // Recompute the fixed point from unused parameters, rather than
        // retaining variance inferred from a now-normalized projection.
        metadata.variances =
            vec![Variance::Bivariant; s.generics.lifetimes.len() + s.generics.params.len()].into();
        metadata.selected_inputs = walker.selected_inputs.into();
        sigs.structs.insert(id, fields);
        sigs.projecting_structs = Default::default();
        sigs.regions.structs.insert(id, metadata);
        changed = true;
    }
    if changed {
        struct_variances(items, sigs, start);
        struct_outlives(items, sigs, start, errors);
    }
    for (id, s) in items.structs.iter().skip(start) {
        if sigs.structs[id].contains(&Ty::ERROR) {
            continue;
        }
        let regions = &sigs.regions.structs[id];
        let lifetimes = s.generics.lifetimes.len();
        let is_const = |i: usize| {
            s.generics
                .params
                .get(i)
                .is_some_and(|param| param.is_const())
        };
        if !(regions.variances.iter().enumerate()).any(|(i, &variance)| {
            variance == Variance::Bivariant && !(i >= lifetimes && is_const(i - lifetimes))
        }) {
            continue;
        }
        let used = used_struct_parameters(
            s,
            regions,
            sigs.struct_projections.get(id).map_or(&[], |row| row),
        );
        for (i, l) in s.generics.lifetimes.iter().enumerate() {
            if !used[i] {
                errors.push((
                    s.loc.file,
                    l.range,
                    format!("lifetime parameter `{}` is never used", l.name),
                ));
            }
        }
        for (i, param) in s.generics.params.iter().enumerate() {
            if !used[lifetimes + i] {
                let fields = sigs.structs[id];
                let recursive = fields.iter().any(|&ty| crate::uses_param(ty, i as u32));
                let how = if recursive {
                    "only used recursively"
                } else {
                    "never used"
                };
                errors.push((
                    s.loc.file,
                    param.range,
                    format!("type parameter `{}` is {how}", param.name),
                ));
            }
        }
    }
}

/// A parameter is used if its variance says so: a recursive occurrence alone
/// is none. A used projection input also determines its associated output,
/// without changing the ADT's field variances.
fn used_struct_parameters(
    data: &flux_hir::Struct,
    regions: &StructRegions,
    projections: &[crate::Projection],
) -> Vec<bool> {
    let lifetimes = data.generics.lifetimes.len();
    let mut used: Vec<_> = regions
        .variances
        .iter()
        .map(|v| *v != Variance::Bivariant)
        .collect();
    let parameters = |types: &[Ty], mut referenced: Vec<usize>| {
        referenced.extend(
            (0..data.generics.params.len())
                .filter(|&i| types.iter().any(|&ty| crate::uses_param(ty, i as u32)))
                .map(|i| lifetimes + i),
        );
        referenced
    };
    let region_index = |r: &Region| match *r {
        Region::Param(index) if (index as usize) < lifetimes => Some(index as usize),
        _ => None,
    };
    for (i, generic) in data.generics.params.iter().enumerate() {
        used[lifetimes + i] |= generic.is_const();
    }

    let bindings = written_projection_bindings(&data.generics);
    let mut rules = Vec::new();
    for (((binding, _, _, index), projection), row) in
        bindings.zip(projections).zip(&regions.projections)
    {
        let alias = projection.alias;
        if binding.name != alias.name || binding.args.is_some() {
            continue;
        }
        let Some((self_row, trait_row)) = regions
            .bound_selfs
            .get(index)
            .zip(regions.bound_traits.get(index))
        else {
            continue;
        };
        let inputs: Vec<_> = self_row
            .iter()
            .chain(&trait_row.lifetimes)
            .chain(trait_row.args.iter().flatten())
            .copied()
            .collect();
        if inputs.contains(&Region::Erased) {
            continue;
        }
        let antecedents = parameters(alias.args, inputs.iter().filter_map(region_index).collect());
        let outputs = parameters(
            &[projection.ty],
            row.iter().filter_map(region_index).collect(),
        );
        rules.push((antecedents, outputs));
    }
    loop {
        let mut changed = false;
        for (inputs, outputs) in &rules {
            if inputs.iter().all(|&i| used.get(i) == Some(&true)) {
                for &i in outputs {
                    if let Some(slot) = used.get_mut(i) {
                        changed |= !std::mem::replace(slot, true);
                    }
                }
            }
        }
        if !changed {
            return used;
        }
    }
}

/// `impl` blocks' headers and associated types.
fn impls(items: &ItemTree, sigs: &mut Signatures, from: flux_hir::ItemCounts, errors: &mut Errors) {
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let names: Vec<Option<Symbol>> = imp
            .generics
            .lifetimes
            .iter()
            .map(|l| Some(l.name))
            .collect();
        let generics: Vec<Symbol> = imp.generics.params.iter().map(|p| p.name).collect();
        let self_ty = sigs.impls[id];
        let mut walker = Walker::new(items, imp.module, names);
        walker.scope = TypeScope {
            generics: &generics,
            defaults: Some(&sigs.trait_defaults),
            signature_of: Some("implementations"),
            ..TypeScope::default()
        };
        walker.add_projection_bounds(&imp.generics);
        walker.elided = Elided::Fresh;
        walker.in_impl_header = true;
        walker.selections = Some(Vec::new());
        walker.expand_alias_selections = true;
        let self_regions = walker.regions(&imp.self_ty, self_ty);
        walker.self_regions = Some(&self_regions);
        walker.scope.self_ty = Some(self_ty);
        let mut header_selections = vec![walker.selections.take().unwrap().into_boxed_slice()];
        let trait_ref = sigs.impl_traits.get(id).copied();
        let mut trait_args: Vec<Box<[Region]>> = Vec::new();
        let mut trait_lifetimes: Box<[Region]> = Box::default();
        if let (Some(trait_ref), Some(bound)) = (trait_ref, &imp.trait_ref) {
            let last = bound.path.segments.len().saturating_sub(1);
            let written = bound.path.args(last);
            // No path in an impl header can omit its lifetime arguments
            // (E0726); explicit `'_` introduces a fresh one.
            let mut lifetimes = Vec::new();
            walker.trait_lifetimes(&bound.path, trait_ref.trait_, true, &mut lifetimes);
            trait_lifetimes = lifetimes.into();
            for (i, &arg) in trait_ref.args.iter().enumerate() {
                walker.selections = Some(Vec::new());
                let regions = match written
                    .filter(|w| !w.parenthesized)
                    .and_then(|w| w.types.get(i))
                {
                    Some(TypeRef::Path(path)) if path.as_name() == Some(kw::SelfUpper) => {
                        walker.selections = Some(header_selections[0].to_vec());
                        self_regions.clone()
                    }
                    Some(t) => walker.regions(t, arg),
                    None if arg == self_ty && trait_default_self(items, trait_ref.trait_, i) => {
                        walker.selections = Some(header_selections[0].to_vec());
                        self_regions.clone()
                    }
                    None if slots(items, arg) != 0 => {
                        walker.errors.push((
                            bound.range,
                            "lifetimes in default trait type arguments are not supported yet"
                                .to_owned(),
                        ));
                        vec![Region::Erased; slots(items, arg)].into()
                    }
                    None if arg.has_aliases() => impl_trait_default_regions(
                        &mut walker,
                        sigs,
                        trait_ref,
                        i,
                        (self_ty, &self_regions),
                        &trait_lifetimes,
                        &trait_args,
                    )
                    .unwrap_or_default(),
                    None => Box::default(),
                };
                trait_args.push(regions);
                header_selections.push(walker.selections.take().unwrap().into_boxed_slice());
            }
        }
        let fresh = std::mem::take(&mut walker.fresh);
        let mut all_names: Vec<LifetimeName> = own_names(&imp.generics).collect();
        all_names.extend(
            fresh
                .iter()
                .map(|&range| LifetimeName { name: None, range }),
        );
        walker.names = all_names.iter().map(|n| n.name).collect();
        walker.scope.self_impl = Some(id);
        if let Some(tr) = trait_ref {
            walker.set_impl_projection_owner(tr, &trait_lifetimes, &trait_args);
        }
        walker.elided = Elided::Missing(None);
        walker.in_impl_header = false;
        let mut type_selections = Vec::new();
        let types: Box<[(Symbol, Box<[Region]>)]> = imp
            .types
            .iter()
            .map(|t| {
                if !t.generics.is_empty() || !t.generics.lifetimes.is_empty() {
                    return (t.name, Box::default());
                }
                let ty = flux_solve::traits::impl_type(sigs, id, t.name).unwrap_or(Ty::ERROR);
                walker.selections = Some(Vec::new());
                let regions = walker.regions(&t.ty, ty);
                type_selections
                    .push((t.name, walker.selections.take().unwrap().into_boxed_slice()));
                (t.name, regions)
            })
            .collect();
        walker.expand_alias_selections = false;
        let mut list = std::mem::take(&mut walker.errors);
        let names = walker.names.clone();
        check_bounds(
            items,
            imp.module,
            &imp.generics,
            std::iter::empty(),
            items.is_core(imp.module),
            true,
            &mut list,
        );
        let mut outlives = Vec::new();
        let mut projection_bounds = Vec::new();
        bounds_outlives(
            items,
            sigs,
            imp.module,
            &imp.generics,
            &names,
            TypeScope {
                generics: &generics,
                self_ty: Some(self_ty),
                ..TypeScope::default()
            },
            Some(&self_regions),
            &mut outlives,
            Some(&mut projection_bounds),
            &mut list,
        );
        dedup(&mut outlives);
        let bounds: Box<[Outlives<Region>]> = outlives.clone().into();
        implied_outlives_with_static(
            items,
            sigs,
            self_ty,
            &self_regions,
            Some(Region::Static),
            &mut outlives,
        );
        // As with the self type, Rust assumes the header's argument types
        // are well formed. The trait declaration's explicit bounds still
        // need proof, e.g. `impl Tr<'a, &'b T>` cannot assume `'b: 'a`.
        if let Some(trait_ref) = trait_ref {
            for (&arg, regions) in trait_ref.args.iter().zip(&trait_args) {
                implied_outlives_with_static(
                    items,
                    sigs,
                    arg,
                    regions,
                    Some(Region::Static),
                    &mut outlives,
                );
            }
        }
        dedup(&mut outlives);
        // A written `where Self: Trait` refers to the exact header
        // occurrence, including its anonymous reference and object regions.
        let (bound_selfs, bound_traits, projections) = bound_regions_with_walker(
            items,
            &imp.generics,
            sigs.impl_predicates.get(id).map_or(&[][..], |p| p),
            sigs.impl_projections.get(id).map_or(&[][..], |p| p),
            &mut list,
            &mut walker,
            None,
        );
        assume_bound_self_outlives(
            items,
            sigs,
            sigs.impl_predicates.get(id).map_or(&[][..], |p| p),
            &bound_traits,
            &mut outlives,
        );
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (imp.file, r, m)));
        sigs.regions.impls.insert(
            id,
            ImplRegions {
                families: Box::default(),
                names: all_names.into(),
                self_ty: self_regions,
                trait_args: trait_args.into(),
                header_selections: header_selections.into(),
                trait_lifetimes,
                types,
                type_selections: type_selections.into(),
                outlives: outlives.into(),
                bounds,
                projection_bounds: projection_bounds.into(),
                bound_selfs,
                bound_traits,
                projections,
            },
        );
    }
}

/// Check associated type values once every impl's tables exist.
fn check_impl_types(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let Some(block) = sigs.regions.impls.get(id) else {
            continue;
        };
        if imp.types.is_empty() {
            continue;
        }
        let families: Vec<_> = imp
            .types
            .iter()
            .filter_map(|ty| Some((ty, &block.families.iter().find(|f| f.0 == ty.name)?.1)))
            .collect();
        // rustc's E0207: an associated type may name only lifetimes the
        // header or the bounds' associated types decide.
        let mut in_bounds = Vec::new();
        for p in imp.generics.predicates.iter() {
            for args in p.bound.path.args.iter().flatten() {
                for b in args.bindings.iter() {
                    lifetimes_in(&b.ty, &mut in_bounds);
                }
            }
        }
        for (i, l) in imp.generics.lifetimes.iter().enumerate() {
            let r = Region::Param(i as u32);
            let decided = block
                .self_ty
                .iter()
                .chain(&block.trait_lifetimes)
                .chain(block.trait_args.iter().flatten())
                .any(|&s| s == r)
                || in_bounds.iter().any(|b| b.name == l.name);
            if !decided && families.iter().any(|(_, family)| family.value.contains(&r)) {
                errors.push((
                    imp.file,
                    l.range,
                    format!(
                        "the lifetime parameter `{}` is not constrained by the impl trait, self type, or predicates",
                        l.name
                    ),
                ));
            }
        }
        // A use of the associated type assumes that its value is well formed.
        let bounds = sigs.impl_predicates.get(id).map_or(&[][..], |p| p);
        let mut list = Vec::new();
        for (written, family) in families {
            let ty = flux_solve::traits::impl_type(sigs, id, written.name).unwrap_or(Ty::ERROR);
            let mut requirements = Vec::new();
            implied_outlives_with_static(
                items,
                sigs,
                ty,
                &family.value,
                Some(Region::Static),
                &mut requirements,
            );
            if requirements.is_empty() {
                continue;
            }
            let schema = sigs
                .impl_families
                .get(id)
                .and_then(|f| f.iter().find(|(name, _)| *name == written.name));
            let own = schema.map_or(&[][..], |(_, schema)| &schema.predicates);
            let predicates: Vec<_> = bounds.iter().chain(own).copied().collect();
            let mut assumptions = block.outlives.to_vec();
            assumptions.extend(family.outlives.iter().copied());
            assume_bound_self_outlives(items, sigs, own, &family.bound_traits, &mut assumptions);
            let input_count = requirements.len();
            check_outlives_requirements(
                items,
                sigs,
                requirements,
                input_count,
                &[(ty, &family.value)],
                &flux_solve::traits::elaborate(sigs, &predicates),
                &assumptions,
                written.ty_range,
                &mut list,
            );
        }
        errors.extend(list.into_iter().map(|(r, m)| (imp.file, r, m)));
    }
}

/// Rebuild a trait default's occurrence in the impl header. Its projection
/// selections can be needed even when the selected type has no region slots.
fn impl_trait_default_regions(
    walker: &mut Walker<'_>,
    sigs: &Signatures,
    trait_ref: crate::TraitRef,
    index: usize,
    (self_ty, self_regions): (Ty, &[Region]),
    lifetimes: &[Region],
    trait_args: &[Box<[Region]>],
) -> Option<Box<[Region]>> {
    let items = walker.items;
    let trait_ = trait_ref.trait_;
    let def = &items.traits[trait_];
    let param = def.generics.params.get(index)?;
    let (written, _) = param.default.as_ref()?;
    let generic = sigs.trait_defaults.get(trait_)?.get(index).copied()??;
    if param.is_const() || generic.has_error() {
        return None;
    }
    let actual: Vec<_> = std::iter::once(self_ty)
        .chain(trait_ref.args[..index].iter().copied())
        .collect();
    if generic.subst(&actual) != trait_ref.args[index] {
        return None;
    }
    let owner = Some(flux_hir::Owner::Trait(trait_));
    let own = Generics::default();
    let generics = crate::generic_names(items, owner, &own);
    let consts = crate::generic_consts(items, def.loc.module, owner, &own);
    let scope = TypeScope {
        generics: &generics,
        consts: &consts,
        self_ty: Some(Ty::param(0, kw::SelfUpper)),
        defaults: Some(&sigs.trait_defaults),
        bounds: sigs.trait_predicates.get(trait_).map_or(&[], |p| p),
        ..TypeScope::default()
    };
    let (table, selections) = written_default_regions(
        items,
        def.loc.module,
        &def.generics,
        written,
        generic,
        scope,
        &mut walker.errors,
    );
    let rows: Vec<_> = std::iter::once(self_regions)
        .chain(trait_args.iter().map(Box::as_ref))
        .collect();
    Some(
        walker
            .instantiate_default_regions(
                (generic, table, selections),
                lifetimes,
                &rows,
                Some(&actual),
            )
            .into(),
    )
}

/// A bound may refer to a projection whose impl is declared later in the
/// crate. Check the header once all impl occurrence rows are available.
fn check_impl_header_wf(
    items: &ItemTree,
    sigs: &Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let Some(block) = sigs.regions.impls.get(id) else {
            continue;
        };
        let bounds = sigs.impl_predicates.get(id).map_or(&[][..], |p| p);
        let mut outlives = block.outlives.to_vec();
        let mut list = Vec::new();
        check_bound_wf(
            items,
            sigs,
            &imp.generics,
            bounds,
            None,
            &block.bound_selfs,
            &block.bound_traits,
            &mut outlives,
            &mut list,
        );
        if let (Some(&trait_ref), Some(bound)) = (sigs.impl_traits.get(id), &imp.trait_ref) {
            let regions = TraitRefRegions {
                associated_inputs: Box::default(),
                bound: 0,
                lifetimes: block.trait_lifetimes.clone(),
                args: block.trait_args.clone(),
            };
            check_trait_wf(
                items,
                sigs,
                &trait_ref.with_self(sigs.impls[id]),
                &flux_solve::traits::elaborate(sigs, bounds),
                &block.self_ty,
                &regions,
                &outlives,
                bound.range,
                &mut list,
            );
        }
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (imp.file, r, m)));
    }
}

/// Rebase the selected impl's explicitly represented header lifetimes onto
/// this impl's Self slots. Substitutions that introduce additional type slots
/// need a richer map and are rejected instead of receiving elided lifetimes.
fn inherited_self_regions(
    items: &ItemTree,
    sigs: &Signatures,
    goal: crate::Predicate,
    actual: &[Region],
    name: Symbol,
    proof: &flux_solve::traits::RigidSolver<'_>,
) -> Option<Box<[Region]>> {
    let (imp, args) = proof
        .select_impl(goal)
        .or_else(|| flux_solve::traits::select_impl(items, sigs, goal))?;
    let header = sigs.impls[imp];
    let regions = sigs.regions.impls.get(imp)?;
    if header.subst(&args) != goal.self_ty
        || slots(items, header) != slots(items, goal.self_ty)
        || regions.self_ty.len() != actual.len()
        || regions.trait_args.iter().any(|r| !r.is_empty())
        || !regions.trait_lifetimes.is_empty()
    {
        return None;
    }
    let mut map = vec![None; regions.names.len()];
    for (&pattern, &target) in regions.self_ty.iter().zip(actual) {
        if !matches!(target, Region::Static | Region::Param(_)) {
            return None;
        }
        match pattern {
            Region::Param(i) => {
                let entry = map.get_mut(i as usize)?;
                if entry.is_some_and(|previous| previous != target) {
                    return None;
                }
                *entry = Some(target);
            }
            Region::Static if target == Region::Static => {}
            _ => return None,
        }
    }
    let ty = flux_solve::traits::impl_type(sigs, imp, name)?;
    let table = regions.types.iter().find(|(n, _)| *n == name)?.1.as_ref();
    if slots(items, ty) != table.len() || slots(items, ty.subst(&args)) != table.len() {
        return None;
    }
    table
        .iter()
        .map(|r| match *r {
            Region::Static => Some(Region::Static),
            Region::Param(i) => map.get(i as usize).copied().flatten(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .map(Into::into)
}

type Selections = Vec<Box<[ProjectionSelection]>>;

/// The slots of `function`'s parameters, with a new lifetime for each elided
/// one, and the projections they select. `walker` is then set up for the
/// return type, whose elided lifetimes the parameters decide.
pub(super) fn parameter_regions(
    walker: &mut Walker<'_>,
    function: &flux_hir::Function,
    types: &[Ty],
    ret: Ty,
) -> (Tables, Selections) {
    let capture =
        walker.qualified_legacy_selections || types.iter().chain([&ret]).any(|ty| ty.has_aliases());
    walker.expand_alias_selections = capture;
    walker.elided = Elided::Fresh;
    let mut fresh = Vec::new();
    let mut selected_inputs = Vec::new();
    let params = function
        .params
        .iter()
        .zip(types)
        .map(|(written, &ty)| {
            walker.selections = capture.then(Vec::new);
            let row = walker.regions(&written.ty, ty);
            if let Some(selections) = walker.selections.take() {
                selected_inputs.push(selections.into_boxed_slice());
            }
            fresh.push(walker.fresh.len());
            row
        })
        .collect();
    walker.elided = walker.return_elision(function, &fresh);
    (params, selected_inputs)
}

/// The lifetimes of `function`'s opaque types and the slots of its return
/// type `ret`, where each opaque type's slots become what it captures.
fn return_regions(
    walker: &mut Walker<'_>,
    sigs: &Signatures,
    id: flux_hir::FunctionId,
    opaque_sigs: &mut [crate::OpaqueSig],
    ret: &mut Ty,
    selected_inputs: &mut Selections,
) -> (Vec<OpaqueRegions>, Box<[Region]>) {
    let function = &walker.items.functions[id];
    let opaques = opaque_regions(id, function, sigs, opaque_sigs, walker);
    if !opaques.is_empty() {
        *ret = ret.map_opaques(&mut |o| {
            let lifetimes = match opaques.get(o.index as usize) {
                Some(r) if o.function == id => r.captures.len() as u32,
                _ => o.lifetimes,
            };
            Ty::opaque(crate::OpaqueTy { lifetimes, ..o })
        });
    }
    let capture = walker.expand_alias_selections;
    walker.selections = capture.then(Vec::new);
    let row = walker.regions(&function.ret, *ret);
    if let Some(selections) = walker.selections.take() {
        selected_inputs.push(selections.into_boxed_slice());
    }
    walker.opaque_captures.clear();
    (opaques, row)
}

/// What a signature's types imply, as they are well formed, after `outlives`.
pub(super) fn assume_signature_wf(
    items: &ItemTree,
    sigs: &Signatures,
    signature: &crate::FnSig,
    params: &[Box<[Region]>],
    ret: &[Region],
    outlives: &mut Vec<Outlives<Region>>,
) {
    let rows = params.iter().map(|row| row.as_ref()).chain([ret]);
    for (&ty, row) in signature.params.iter().chain([&signature.ret]).zip(rows) {
        implied_outlives_with_static(items, sigs, ty, row, Some(Region::Static), outlives);
    }
    outlives.retain(|p| match *p {
        Outlives::Region(a, b) => a != Region::Erased && b != Region::Erased && a != b,
        Outlives::Type(_, b) => b != Region::Erased,
    });
    dedup(outlives);
}

/// Reconstruct a trait method's represented signature and lifetime contract.
/// Admission compares this independent result with every stored table.
pub(super) fn safe_method_contract(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::FunctionId,
) -> Option<(crate::FnSig, FnRegions, crate::traits::Bounds)> {
    let function = items.functions.get(id)?;
    let Some(flux_hir::Owner::Trait(owner)) = function.owner else {
        return None;
    };
    let declaration = items.traits.get(owner)?;
    let owner_names: Vec<_> = own_names(&declaration.generics).collect();
    let names = crate::generic_names(items, function.owner, &function.generics);
    let consts = crate::generic_consts(
        items,
        function.loc.module,
        function.owner,
        &function.generics,
    );
    let self_ty = Ty::param(0, kw::SelfUpper);
    let owner_bounds = flux_solve::traits::owner_predicates(items, sigs, function.owner);
    let lens = crate::ArrayLens::new(&sigs.array_lens, &sigs.arg_tys);
    let scope = TypeScope {
        self_ty: Some(self_ty),
        function: Some(id),
        generics: &names,
        consts: &consts,
        bounds: &owner_bounds,
        signature_of: Some("functions"),
        defaults: Some(&sigs.trait_defaults),
        struct_fields: Some(&sigs.structs),
        lens: Some(&lens),
        ..TypeScope::default()
    };
    let mut errors = Vec::new();
    let bounds = crate::resolve_predicates(
        items,
        sigs,
        function.loc.module,
        &function.generics,
        scope,
        &mut errors,
    );
    let environment: Vec<_> = owner_bounds
        .iter()
        .chain(&bounds.predicates)
        .copied()
        .collect();
    let environment = flux_solve::traits::elaborate(sigs, &environment);
    let scope = TypeScope {
        bounds: &environment,
        ..scope
    };
    let mut signature = crate::FnSig {
        params: function
            .params
            .iter()
            .map(|parameter| {
                crate::resolve_type(
                    items,
                    function.loc.module,
                    &parameter.ty,
                    scope,
                    parameter.range,
                    &mut errors,
                )
            })
            .collect(),
        ret: crate::resolve_type(
            items,
            function.loc.module,
            &function.ret,
            scope,
            function.ret_range,
            &mut errors,
        ),
    };
    let mut walker = Walker::new(
        items,
        function.loc.module,
        owner_names
            .iter()
            .map(|name| name.name)
            .chain(function.generics.lifetimes.iter().map(|l| Some(l.name)))
            .collect(),
    );
    walker.scope = scope;
    walker.self_projection_owner = Some((
        owner,
        (0..owner_names.len() as u32).map(Region::Param).collect(),
    ));
    walker.add_trait_projection_bounds(owner);
    walker.add_projection_bounds(&declaration.generics);
    walker.add_projection_bounds(&function.generics);
    let (params, mut selected_inputs) =
        parameter_regions(&mut walker, function, &signature.params, signature.ret);
    let mut opaque_sigs = crate::opaque_sigs(items, function, scope, &mut errors);
    let (opaques, ret) = return_regions(
        &mut walker,
        sigs,
        id,
        &mut opaque_sigs,
        &mut signature.ret,
        &mut selected_inputs,
    );
    if sigs.opaques.get(id).map_or(&[][..], |sigs| sigs) != opaque_sigs.as_ref() {
        return None;
    }
    let mut all_names = owner_names;
    all_names.extend(function.generics.lifetimes.iter().map(|l| LifetimeName {
        name: Some(l.name),
        range: l.range,
    }));
    all_names.extend(
        walker
            .fresh
            .iter()
            .map(|&range| LifetimeName { name: None, range }),
    );
    errors.append(&mut walker.errors);
    let region_names: Vec<_> = all_names.iter().map(|name| name.name).collect();
    let mut outlives = trait_outlives_contract(items, sigs, owner)?.to_vec();
    assume_trait_method_outlives(items, sigs, owner, &mut outlives);
    bounds_outlives(
        items,
        sigs,
        function.loc.module,
        &function.generics,
        &region_names,
        scope,
        None,
        &mut outlives,
        None,
        &mut errors,
    );
    assume_signature_wf(items, sigs, &signature, &params, &ret, &mut outlives);
    walker.names = region_names.clone();
    let (bound_selfs, bound_traits, projections) = bound_regions_with_walker(
        items,
        &function.generics,
        &bounds.predicates,
        &bounds.projections,
        &mut errors,
        &mut walker,
        None,
    );
    check_bound_wf(
        items,
        sigs,
        &function.generics,
        &bounds.predicates,
        Some(&environment),
        &bound_selfs,
        &bound_traits,
        &mut outlives,
        &mut errors,
    );
    if !errors.is_empty()
        || !lens.missing.borrow().is_empty()
        || !lens.new_arg_tys.borrow().is_empty()
    {
        return None;
    }
    let mut regions = FnRegions {
        owner: declaration.generics.lifetimes.len() as u32,
        names: all_names.into(),
        params,
        ret,
        selected_inputs: selected_inputs.into(),
        outlives: outlives.into(),
        projection_bounds: Box::default(),
        has_bounds: !function.generics.outlives.is_empty()
            || !function.generics.type_outlives.is_empty(),
        callback_binder: CallbackBinder::Unclassified,
        bound_selfs,
        bound_traits,
        projections,
        opaques: opaques.into(),
    };
    regions.callback_binder = callback_binder(items, sigs, id, &regions);
    Some((signature, regions, bounds))
}

/// Original projection occurrences in one trait bound. Normalized predicate
/// types cannot recover these inputs after selection changes the output shape.
pub struct BoundProjectionSelections {
    /// The original bound, excluded while proving its input formation.
    pub predicate: crate::Predicate,
    /// Self, trait arguments and equality results in occurrence order.
    pub types: Box<[Ty]>,
    /// Selection inputs before normalizing any associated output.
    pub selections: Box<[ProjectionSelection]>,
}

/// Reconstruct selected projections in a function's written trait bounds,
/// including its owner's bounds, without adding the selected prerequisites as
/// assumptions. This uses HIR and the existing region walker, independent of storage.
pub fn function_bound_projection_selections(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::FunctionId,
) -> Option<Vec<BoundProjectionSelections>> {
    let data = &items.functions[id];
    let groups: Vec<_> = items
        .owner_generics(data.owner)
        .into_iter()
        .chain([&data.generics])
        .collect();
    if groups.iter().all(|g| g.predicates.is_empty()) {
        return Some(Vec::new());
    }
    let metadata = sigs.regions.fns.get(id)?;
    let names = crate::generic_names(items, data.owner, &data.generics);
    let consts = crate::generic_consts(items, data.loc.module, data.owner, &data.generics);
    let lens = crate::ArrayLens::new(&sigs.array_lens, &sigs.arg_tys);
    let memberships = flux_solve::traits::predicates_of(items, sigs, id);
    let resolved_bounds = flux_solve::traits::elaborate(sigs, &memberships);
    let self_trait = items
        .impl_of(id)
        .and_then(|imp| sigs.impl_traits.get(imp).copied());
    let self_bounds = flux_solve::traits::associated_self_bounds(
        sigs,
        self_trait,
        crate::self_ty(sigs, data.owner),
    );
    let scope = TypeScope {
        self_ty: crate::self_ty(sigs, data.owner).or_else(|| {
            data.ctor.map(|(strukt, _)| {
                Ty::adt(
                    strukt,
                    items.structs[strukt].name,
                    &crate::params_of(&data.generics, 0),
                )
            })
        }),
        self_trait,
        self_types: items
            .impl_of(id)
            .and_then(|imp| sigs.impl_types.get(imp))
            .map_or(&[], |t| t),
        bounds: &resolved_bounds,
        self_supertraits: self_bounds.get(1..).unwrap_or(&[]),
        generics: &names,
        consts: &consts,
        lens: Some(&lens),
        defaults: Some(&sigs.trait_defaults),
        struct_fields: Some(&sigs.structs),
        signature_of: Some("functions"),
        ..TypeScope::default()
    };
    let mut walker = Walker::new(
        items,
        data.loc.module,
        metadata.names.iter().map(|n| n.name).collect(),
    );
    walker.scope = scope;
    walker.expand_alias_selections = true;
    let constructor_regions: Vec<_> = (0..data.generics.lifetimes.len() as u32)
        .map(Region::Param)
        .collect();
    if data.ctor.is_some() {
        walker.self_regions = Some(&constructor_regions);
    }
    if let Some(flux_hir::Owner::Impl(owner)) = data.owner {
        let rows = sigs.regions.impls.get(owner)?;
        walker.self_regions = Some(&rows.self_ty);
        walker.self_selections = rows.header_selections.first().map_or(&[], |row| row);
        walker.self_types = &rows.types;
        walker.self_type_selections = &rows.type_selections;
        if let Some(&tr) = sigs.impl_traits.get(owner) {
            walker.set_impl_projection_owner(tr, &rows.trait_lifetimes, &rows.trait_args);
        }
    }
    if let Some(flux_hir::Owner::Trait(owner)) = data.owner {
        walker.self_projection_owner =
            Some((owner, (0..metadata.owner).map(Region::Param).collect()));
    }
    for group in &groups {
        walker.add_projection_bounds(group);
    }
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for group in groups {
        for written in &group.predicates {
            // Quantified assumptions have a scoped well-formed input domain;
            // their prerequisites are not global declaration requirements.
            let args = written
                .bound
                .path
                .args(written.bound.path.segments.len().saturating_sub(1));
            if !written.bound.bound_lifetimes.is_empty() || args.is_some_and(|a| a.parenthesized) {
                continue;
            }
            let single = Generics {
                predicates: vec![written.clone()].into(),
                outlives: group.outlives.clone(),
                ..Generics::default()
            };
            let raw = crate::traits::resolve_predicates(
                items,
                data.loc.module,
                &single,
                scope,
                &mut errors,
            );
            if !errors.is_empty() || raw.predicates.len() != 1 {
                return None;
            }
            let predicate = raw.predicates[0];
            let types: Vec<_> = std::iter::once(predicate.self_ty)
                .chain(predicate.trait_ref.args.iter().copied())
                .chain(raw.projections.iter().map(|p| p.ty))
                .collect();
            if types.iter().all(|ty| !ty.has_aliases()) {
                continue;
            }
            let equalities = flux_solve::traits::caller_projections_of(items, sigs, id);
            let unsized_params = flux_solve::unsized_params(items, data.owner, &data.generics);
            let proof = flux_solve::traits::RigidSolver::new(
                items,
                sigs,
                &memberships,
                &equalities,
                &unsized_params,
            );
            fn has_selected_projection(
                ty: Ty,
                items: &ItemTree,
                sigs: &Signatures,
                memberships: &[crate::Predicate],
                proof: &flux_solve::traits::RigidSolver<'_>,
            ) -> bool {
                if let TyKind::Alias(alias) = ty.kind() {
                    let goal = crate::Predicate {
                        self_ty: proof.normalize_ty(alias.self_ty(), None),
                        trait_ref: crate::TraitRef {
                            trait_: alias.trait_,
                            name: alias.trait_name,
                            args: Ty::list(
                                &alias.args[1..]
                                    .iter()
                                    .map(|&t| proof.normalize_ty(t, None))
                                    .collect::<Vec<_>>(),
                            ),
                        },
                    };
                    // A region-free caller membership owns its abstract
                    // output even when a blanket impl could also match it.
                    // Region-bearing owners need their exact occurrence rows.
                    let assumed = alias.owner_lifetimes == 0
                        && alias.args.iter().all(|&arg| slots(items, arg) == 0)
                        && flux_solve::traits::in_env(sigs, memberships, goal);
                    if !assumed
                        && proof.normalize_ty(ty, None) != ty
                        && proof.candidate(goal).is_some()
                    {
                        return true;
                    }
                }
                ty.children()
                    .any(|child| has_selected_projection(child, items, sigs, memberships, proof))
            }
            if !types
                .iter()
                .any(|ty| has_selected_projection(*ty, items, sigs, &memberships, &proof))
            {
                continue;
            }
            walker.selections = Some(Vec::new());
            let _ = bound_regions_with_walker(
                items,
                &single,
                &raw.predicates,
                &raw.projections,
                &mut errors,
                &mut walker,
                None,
            );
            let selections = walker.selections.take()?;
            if !errors.is_empty() {
                return None;
            }
            // Family-local parameters need their own occurrence recipes.
            if selections
                .iter()
                .any(|s| s.alias.family_lifetimes != 0 || !s.alias.family_args.is_empty())
            {
                continue;
            }
            out.push(BoundProjectionSelections {
                predicate,
                types: types.into(),
                selections: selections.into(),
            });
        }
    }
    Some(out)
}

/// The associated types of an `impl` block's supertraits whose regions are
/// unknown, and the regions of the others.
type InheritedSelfTypes = (Vec<Symbol>, Vec<(Symbol, Box<[Region]>)>);

/// The regions of the associated types that `Self` has in the `impl` block
/// `imp` through supertraits. The block's own have tables in its lifetime
/// namespace. These must be mapped from the selected supertrait impl, never
/// elided as a borrow of the receiver.
fn inherited_self_types(
    items: &ItemTree,
    sigs: &Signatures,
    imp: flux_hir::ImplId,
) -> InheritedSelfTypes {
    let (self_types, self_regions) = match sigs.regions.impls.get(imp) {
        Some(r) => (&*r.types, &*r.self_ty),
        None => (&[][..], &[][..]),
    };
    let mut unmapped = Vec::new();
    let self_ty = sigs.impls[imp];
    let candidates = flux_solve::traits::associated_self_bounds(
        sigs,
        sigs.impl_traits.get(imp).copied(),
        Some(self_ty),
    );
    let memberships =
        flux_solve::traits::elaborate(sigs, sigs.impl_predicates.get(imp).map_or(&[], |p| p));
    let projections = flux_solve::traits::caller_owner_projections_of(
        items,
        sigs,
        Some(flux_hir::Owner::Impl(imp)),
    );
    let parameters = flux_solve::unsized_params(
        items,
        Some(flux_hir::Owner::Impl(imp)),
        &flux_hir::Generics::default(),
    );
    let proof =
        flux_solve::traits::RigidSolver::new(items, sigs, &memberships, &projections, &parameters);
    let definitions =
        flux_solve::traits::associated_self_types(items, sigs, &candidates, Some(&proof));
    let owner_scope = crate::TypeScope {
        bounds: &memberships,
        unsized_params: &parameters,
        ..crate::TypeScope::default()
    };
    let mut tables = Vec::new();
    for candidate in candidates.iter().skip(1) {
        for associated in &items.traits[candidate.trait_ref.trait_].types {
            if self_types
                .iter()
                .chain(tables.iter())
                .any(|(name, _)| *name == associated.name)
            {
                continue;
            }
            let table = definitions
                .iter()
                .find(|(tr, name, ty)| {
                    *tr == candidate.trait_ref
                        && *name == associated.name
                        && (is_closed_region_free(items, *ty)
                            || (slots(items, *ty) == 0
                                && !ty.has_aliases()
                                && !ty.has_opaques()
                                && selected::generic_zero_row_projection(
                                    items,
                                    sigs,
                                    flux_solve::traits::alias_of(items, *tr, self_ty, *name),
                                    *ty,
                                    owner_scope,
                                    &projections,
                                )))
                })
                .map(|_| Box::default())
                .or_else(|| {
                    inherited_self_regions(
                        items,
                        sigs,
                        *candidate,
                        self_regions,
                        associated.name,
                        &proof,
                    )
                });
            match table {
                Some(regions) => tables.push((associated.name, regions)),
                None => unmapped.push(associated.name),
            }
        }
    }
    (unmapped, tables)
}

/// Functions' parameters and return types, with elision, and their
/// bounds.
fn functions(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: flux_hir::ItemCounts,
    errors: &mut Errors,
) {
    let mut trait_owner_outlives = rustc_hash::FxHashMap::default();
    let mut impl_self_types = rustc_hash::FxHashMap::default();
    let no_self_types = InheritedSelfTypes::default();
    for (id, function) in items.functions.iter().skip(from.functions as usize) {
        let mut owner_names: Vec<LifetimeName> = Vec::new();
        let mut owner_outlives: Vec<Outlives<Region>> = Vec::new();
        let mut self_regions: Option<Box<[Region]>> = None;
        let mut self_selections = &[][..];
        let mut self_types: Box<[(Symbol, Box<[Region]>)]> = Box::default();
        let mut self_type_selections = &[][..];
        if let Some(flux_hir::Owner::Impl(imp)) = function.owner
            && let Some(r) = sigs.regions.impls.get(imp)
        {
            owner_names = r.names.to_vec();
            owner_outlives = r.outlives.to_vec();
            self_regions = Some(r.self_ty.clone());
            self_selections = r.header_selections.first().map_or(&[], |row| row);
            self_types = r.types.clone();
            self_type_selections = &r.type_selections;
        }
        if let Some(flux_hir::Owner::Trait(trait_)) = function.owner
            && let Some(r) = sigs.regions.traits.get(trait_)
        {
            owner_names = r.names.to_vec();
            owner_outlives = trait_owner_outlives
                .entry(trait_)
                .or_insert_with(|| {
                    let mut outlives = r.outlives.to_vec();
                    assume_trait_method_outlives(items, sigs, trait_, &mut outlives);
                    outlives
                })
                .clone();
        }
        let (unmapped_self_types, inherited_self_types) = match function.owner {
            Some(flux_hir::Owner::Impl(imp)) => &*impl_self_types
                .entry(imp)
                .or_insert_with(|| inherited_self_types(items, sigs, imp)),
            _ => &no_self_types,
        };
        let owner_count = owner_names.len() as u32;
        let mut names: Vec<Option<Symbol>> = owner_names.iter().map(|n| n.name).collect();
        names.extend(function.generics.lifetimes.iter().map(|l| Some(l.name)));
        let generics = crate::generic_names(items, function.owner, &function.generics);
        let self_ty = crate::self_ty(sigs, function.owner).or_else(|| {
            function.ctor.map(|(strukt, _)| {
                Ty::adt(
                    strukt,
                    items.structs[strukt].name,
                    &crate::params_of(&function.generics, 0),
                )
            })
        });
        if function.ctor.is_some() && self_regions.is_none() {
            self_regions = Some(
                (0..function.generics.lifetimes.len() as u32)
                    .map(Region::Param)
                    .collect(),
            );
        }
        let self_trait = items
            .impl_of(id)
            .and_then(|imp| sigs.impl_traits.get(imp).copied());
        let resolved_self_types = items
            .impl_of(id)
            .filter(|_| self_trait.is_some())
            .and_then(|imp| sigs.impl_types.get(imp))
            .map_or(&[][..], |types| types.as_ref());
        let resolved_bounds = flux_solve::traits::predicates_of(items, sigs, id);
        let mut walker = Walker::new(items, function.loc.module, names);
        walker.self_regions = self_regions.as_deref();
        walker.self_selections = self_selections;
        walker.self_types = &self_types;
        walker.self_type_selections = self_type_selections;
        walker.unmapped_self_types = unmapped_self_types;
        walker.inherited_self_types = inherited_self_types;
        walker.scope = TypeScope {
            self_ty,
            self_impl: items.impl_of(id),
            self_trait,
            self_types: resolved_self_types,
            bounds: &resolved_bounds,
            generics: &generics,
            defaults: Some(&sigs.trait_defaults),
            signature_of: Some("functions"),
            ..TypeScope::default()
        };
        match function.owner {
            Some(flux_hir::Owner::Trait(owner)) => {
                walker.add_trait_projection_bounds(owner);
                walker.self_projection_owner =
                    Some((owner, (0..owner_count).map(Region::Param).collect()));
            }
            Some(flux_hir::Owner::Impl(owner)) => {
                if let (Some(&tr), Some(rows)) =
                    (sigs.impl_traits.get(owner), sigs.regions.impls.get(owner))
                {
                    walker.set_impl_projection_owner(tr, &rows.trait_lifetimes, &rows.trait_args);
                }
            }
            None => {}
        }
        if let Some(flux_hir::Owner::Impl(owner)) = function.owner
            && let (Some(self_ty), Some(trait_), Some(bound)) = (
                self_ty,
                items.impls[owner].trait_,
                &items.impls[owner].trait_ref,
            )
        {
            walker.add_projection_owner(self_ty, trait_, bound);
        }
        for generics in items
            .owner_generics(function.owner)
            .into_iter()
            .chain([&function.generics])
        {
            walker.add_projection_bounds(generics);
        }
        let mut signature = sigs.fns[id].clone();
        // Trait-impl comparison replays only qualified legacy inputs.
        walker.qualified_legacy_selections = self_trait.is_some();
        let (params, mut selected_inputs) =
            parameter_regions(&mut walker, function, &signature.params, signature.ret);
        let mut opaque_sigs = sigs.opaques.get(id).cloned().unwrap_or_default();
        let (opaques, ret) = return_regions(
            &mut walker,
            sigs,
            id,
            &mut opaque_sigs,
            &mut signature.ret,
            &mut selected_inputs,
        );
        if !opaques.is_empty() {
            sigs.opaques.insert(id, opaque_sigs);
            if let Some(sig) = sigs.fns.get_mut(id) {
                sig.ret = signature.ret;
            }
        }
        let fresh = std::mem::take(&mut walker.fresh);
        let mut all_names = owner_names;
        all_names.extend(own_names(&function.generics));
        all_names.extend(
            fresh
                .iter()
                .map(|&range| LifetimeName { name: None, range }),
        );
        let names: Vec<Option<Symbol>> = all_names.iter().map(|n| n.name).collect();
        let mut list = std::mem::take(&mut walker.errors);
        check_bounds(
            items,
            function.loc.module,
            &function.generics,
            std::iter::empty(),
            items.is_core(function.loc.module),
            true,
            &mut list,
        );
        let mut outlives = owner_outlives;
        let mut projection_bounds = Vec::new();
        // Trait methods also require a comparison with the bounds on the
        // trait declaration. Free functions and inherent methods need only
        // the ordinary body and call checks.
        let standalone = function.owner.is_none_or(|owner| {
            owner
                .as_impl()
                .is_some_and(|id| items.impls[id].trait_.is_none())
        });
        bounds_outlives(
            items,
            sigs,
            function.loc.module,
            &function.generics,
            &names,
            walker.scope,
            self_regions.as_deref(),
            &mut outlives,
            standalone.then_some(&mut projection_bounds),
            &mut list,
        );
        assume_signature_wf(items, sigs, &signature, &params, &ret, &mut outlives);
        walker.names = names.clone();
        let (bound_selfs, bound_traits, projections) = bound_regions_with_walker(
            items,
            &function.generics,
            sigs.fn_predicates.get(id).map_or(&[][..], |p| p),
            sigs.fn_projections.get(id).map_or(&[][..], |p| p),
            &mut list,
            &mut walker,
            None,
        );
        check_bound_wf(
            items,
            sigs,
            &function.generics,
            sigs.fn_predicates.get(id).map_or(&[][..], |p| p),
            Some(&resolved_bounds),
            &bound_selfs,
            &bound_traits,
            &mut outlives,
            &mut list,
        );
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (function.loc.file, r, m)));
        let mut regions = FnRegions {
            names: all_names.into(),
            owner: owner_count,
            params,
            ret,
            selected_inputs: selected_inputs.into(),
            outlives: outlives.into(),
            projection_bounds: projection_bounds.into(),
            has_bounds: !function.generics.outlives.is_empty()
                || !function.generics.type_outlives.is_empty(),
            callback_binder: CallbackBinder::Unclassified,
            bound_selfs,
            bound_traits,
            projections,
            opaques: opaques.into(),
        };
        regions.callback_binder = callback_binder(items, sigs, id, &regions);
        sigs.regions.fns.insert(id, regions);
    }
}

/// Classify the supported callback boundary from both source and resolved
/// tables. Source traversal is essential: aliases/projections can erase a
/// lifetime argument without making its occurrence in a predicate late-bound.
/// HIR has already elided its supported single Fn binder; unsupported named or
/// multiple binders are diagnosed by lowering and are not admitted here.
pub(super) fn callback_binder(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::FunctionId,
    regions: &FnRegions,
) -> CallbackBinder {
    let function = &items.functions[id];
    let owner_names = match function.owner {
        Some(flux_hir::Owner::Impl(owner)) => sigs.regions.impls.get(owner).map(|r| &*r.names),
        Some(flux_hir::Owner::Trait(owner)) => sigs.regions.traits.get(owner).map(|r| &*r.names),
        None => Some(&[][..]),
    };
    let Some(owner_names) = owner_names else {
        return CallbackBinder::Unclassified;
    };
    if regions.owner as usize != owner_names.len()
        || regions.names.get(..owner_names.len()) != Some(owner_names)
    {
        return CallbackBinder::Unclassified;
    }
    let predicates = sigs.fn_predicates.get(id).map_or(&[][..], |p| p);
    let projections = sigs.fn_projections.get(id).map_or(&[][..], |p| p);
    if regions.owner as usize > regions.names.len()
        || predicates.len() != function.generics.predicates.len()
        || regions.bound_selfs.len() != predicates.len()
        || regions.bound_traits.len() != predicates.len()
        || regions.projections.len() != projections.len()
    {
        return CallbackBinder::Unclassified;
    }
    if regions.has_bounds
        != (!function.generics.outlives.is_empty() || !function.generics.type_outlives.is_empty())
    {
        return CallbackBinder::Unclassified;
    }
    // A type-only `T: 'static` condition must still be proved on reification,
    // but it does not make the independent input loans early-bound.
    let mut early = vec![false; regions.names.len()];
    let own = |r: Region| match r {
        Region::Param(i) if (i as usize) < regions.names.len() => Some(i >= regions.owner),
        Region::Param(_) => None,
        // Fn input slots are elided/Erased here, and Output can use Late.
        Region::Static | Region::Erased | Region::Late(_) => Some(false),
    };
    for ((p, self_table), trait_table) in predicates
        .iter()
        .zip(regions.bound_selfs.iter())
        .zip(regions.bound_traits.iter())
    {
        if self_table.len() != slots(items, p.self_ty)
            || trait_table.lifetimes.len()
                != items.traits[p.trait_ref.trait_].generics.lifetimes.len()
            || trait_table.args.len() != p.trait_ref.args.len()
            || trait_table
                .args
                .iter()
                .zip(p.trait_ref.args.iter())
                .any(|(table, &ty)| table.len() != slots(items, ty))
        {
            return CallbackBinder::Unclassified;
        }
    }
    if projections
        .iter()
        .zip(regions.projections.iter())
        .any(|(p, table)| table.len() != slots(items, p.ty))
    {
        return CallbackBinder::Unclassified;
    }
    for &r in regions
        .bound_selfs
        .iter()
        .flatten()
        .chain(
            regions
                .bound_traits
                .iter()
                .flat_map(|t| t.lifetimes.iter().chain(t.args.iter().flatten())),
        )
        .chain(regions.projections.iter().flatten())
    {
        let Some(is_own) = own(r) else {
            return CallbackBinder::Unclassified;
        };
        if is_own && let Region::Param(i) = r {
            early[i as usize] = true;
        }
    }
    let mut written = Vec::new();
    for p in &function.generics.predicates {
        let start = written.len();
        if !callback_type_lifetimes(&p.ty, &mut written)
            || !callback_path_lifetimes(&p.bound.path, &mut written)
        {
            return CallbackBinder::Unclassified;
        }
        let mut local = written.split_off(start);
        local.retain(|l| !p.bound.bound_lifetimes.contains(&l.name));
        written.extend(local);
    }
    for predicate in &function.generics.outlives {
        written.extend([predicate.longer, predicate.shorter]);
    }
    for predicate in &function.generics.type_outlives {
        written.push(predicate.lifetime);
        if !callback_type_lifetimes(&predicate.ty, &mut written) {
            return CallbackBinder::Unclassified;
        }
    }
    for lifetime in written {
        if lifetime.is_static() || lifetime.is_anonymous() {
            continue;
        }
        // Match Walker::named: nearest declaration wins, owner prefix first.
        // Supported Fn binder names have been removed by HIR, not confused
        // with this function's own names.
        let Some(i) = regions
            .names
            .iter()
            .rposition(|n| n.name == Some(lifetime.name))
        else {
            return CallbackBinder::Unclassified;
        };
        early[i] |= i >= regions.owner as usize;
    }
    // A predicate may fix one lifetime without fixing the signature's other
    // loans: `R: Read<'de>` does not bind an independent slice input `'s`.
    // Keep the conservative boundary whenever an early slot actually occurs
    // in the signature. Predicate-only slots remain callee obligations.
    let mut bound = regions
        .params
        .iter()
        .flatten()
        .chain(regions.ret.iter())
        .any(|r| matches!(*r, Region::Param(i) if early.get(i as usize).copied().unwrap_or(true)));
    if early.iter().any(|&slot| slot) {
        let mut signature = Vec::new();
        if !function
            .params
            .iter()
            .all(|p| callback_type_lifetimes(&p.ty, &mut signature))
            || !callback_type_lifetimes(&function.ret, &mut signature)
        {
            return CallbackBinder::Unclassified;
        }
        // Do not infer independence from a missing row when an alias, nested
        // pointer or object syntactically carries the early lifetime.
        bound |= signature.iter().any(|lifetime| {
            regions
                .names
                .iter()
                .rposition(|name| name.name == Some(lifetime.name))
                .is_some_and(|i| early[i])
        });
    }
    if bound {
        CallbackBinder::SignatureBound
    } else {
        if !regions.has_bounds {
            return CallbackBinder::Independent;
        }
        // Independent input binders do not erase type-only conditions such as
        // `T: 'static`. Reconstruct those conditions before certifying a table
        // that reification will later use to prove the function's obligations.
        let names: Vec<_> = regions.names.iter().map(|name| name.name).collect();
        let type_names = crate::generic_names(items, function.owner, &function.generics);
        let predicates = flux_solve::traits::predicates_of(items, sigs, id);
        let mut required = Vec::new();
        let mut errors = Vec::new();
        bounds_outlives(
            items,
            sigs,
            function.loc.module,
            &function.generics,
            &names,
            TypeScope {
                generics: &type_names,
                self_ty: crate::self_ty(sigs, function.owner),
                bounds: &predicates,
                ..TypeScope::default()
            },
            function.owner.and_then(|owner| match owner {
                flux_hir::Owner::Impl(id) => sigs.regions.impls.get(id).map(|r| r.self_ty.as_ref()),
                _ => None,
            }),
            &mut required,
            None,
            &mut errors,
        );
        if !errors.is_empty()
            || required.iter().any(|condition| match *condition {
                Outlives::Region(a, b) if a == b => false,
                _ => !regions.outlives.contains(condition),
            })
        {
            return CallbackBinder::Unclassified;
        }
        CallbackBinder::Independent
    }
}

pub(super) fn callback_path_lifetimes(path: &Path, out: &mut Vec<LifetimeRef>) -> bool {
    if let Some(q) = &path.qself
        && (!callback_type_lifetimes(&q.ty, out)
            || q.trait_
                .as_ref()
                .is_some_and(|t| !callback_path_lifetimes(t, out)))
    {
        return false;
    }
    for args in path.args.iter().flatten() {
        let start = out.len();
        out.extend(args.lifetimes.iter().copied());
        if !args.types.iter().all(|t| callback_type_lifetimes(t, out))
            || !args
                .bindings
                .iter()
                .all(|b| callback_type_lifetimes(&b.ty, out))
        {
            return false;
        }
        let mut tail = out.split_off(start);
        tail.retain(|l| !args.bound_lifetimes.contains(&l.name));
        out.extend(tail);
    }
    true
}

pub(super) fn callback_type_lifetimes(ty: &TypeRef, out: &mut Vec<LifetimeRef>) -> bool {
    match ty {
        TypeRef::Ref {
            lifetime, pointee, ..
        } => {
            out.extend(lifetime.iter().copied());
            callback_type_lifetimes(pointee, out)
        }
        TypeRef::Path(p) => callback_path_lifetimes(p, out),
        TypeRef::Tuple(ts) => ts.iter().all(|t| callback_type_lifetimes(t, out)),
        TypeRef::Ptr { pointee, .. } | TypeRef::Slice(pointee) => {
            callback_type_lifetimes(pointee, out)
        }
        TypeRef::Array { elem, len } => {
            callback_type_lifetimes(elem, out) && callback_const_lifetimes(len, out)
        }
        TypeRef::Const(c) => callback_const_lifetimes(c, out),
        TypeRef::FnPtr { params, ret, .. } => {
            params.iter().all(|t| callback_type_lifetimes(t, out))
                && callback_type_lifetimes(ret, out)
        }
        TypeRef::Dyn(d) => {
            out.extend(d.lifetime);
            d.bounds
                .iter()
                .all(|b| callback_path_lifetimes(&b.path, out))
        }
        TypeRef::Never | TypeRef::ImplParam(_) => true,
        // These have no complete predicate mapping at this boundary.
        TypeRef::Infer | TypeRef::Error | TypeRef::ImplTrait(_) | TypeRef::Opaque(_) => false,
    }
}

/// Find lifetime arguments on constant paths. Anonymous constants are
/// separate items and cannot name the enclosing signature's parameters.
fn callback_const_lifetimes(c: &flux_hir::ArrayLen, out: &mut Vec<LifetimeRef>) -> bool {
    match &c.kind {
        flux_hir::ArrayLenKind::Path(p) => callback_path_lifetimes(p, out),
        flux_hir::ArrayLenKind::Lit { .. }
        | flux_hir::ArrayLenKind::NegLit { .. }
        | flux_hir::ArrayLenKind::Const(_)
        | flux_hir::ArrayLenKind::Bool(_)
        | flux_hir::ArrayLenKind::Char(_)
        | flux_hir::ArrayLenKind::Anon(..) => true,
        flux_hir::ArrayLenKind::Infer | flux_hir::ArrayLenKind::Error => false,
    }
}

/// Erased equality with Self is insufficient: a default `&'static T` can
/// have the same Ty as Self while carrying different regions.
pub(super) fn trait_default_self(
    items: &ItemTree,
    trait_: flux_hir::TraitId,
    index: usize,
) -> bool {
    matches!(items.traits[trait_].generics.params.get(index).and_then(|p| p.default.as_ref()),
        Some((TypeRef::Path(path), _)) if path.as_name() == Some(kw::SelfUpper))
}

/// Original trait header predicates and equalities in its owner namespace.
/// No selected implementation requirements are included in these assumptions.
/// Complete source occurrences for a trait header, before selecting only its
/// non-Self predicates for inherited method obligations.
pub struct TraitBoundRegions {
    pub schema: Generics,
    pub predicates: Vec<crate::Predicate>,
    pub subjects: Tables,
    pub traits: Box<[TraitRefRegions]>,
    pub projections: Tables,
    own_indices: Vec<usize>,
}

pub fn trait_bound_regions(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::TraitId,
) -> Option<(Tables, Box<[TraitRefRegions]>, Tables)> {
    let full = trait_bound_schemes(items, sigs, id)?;
    Some((
        full.own_indices
            .iter()
            .map(|&i| full.subjects[i].clone())
            .collect(),
        full.own_indices
            .iter()
            .map(|&i| full.traits[i].clone())
            .collect(),
        full.projections.clone(),
    ))
}

pub fn trait_bound_schemes(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::TraitId,
) -> Option<Rc<TraitBoundRegions>> {
    projection_outlives::cached_trait_bounds(items, sigs, id, || {
        resolve_trait_bounds(items, sigs, id)
    })
}

fn resolve_trait_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::TraitId,
) -> Option<TraitBoundRegions> {
    let data = &items.traits[id];
    let names: Vec<_> = sigs
        .regions
        .traits
        .get(id)?
        .names
        .iter()
        .map(|n| n.name)
        .collect();
    let generics = crate::generic_names(
        items,
        Some(flux_hir::Owner::Trait(id)),
        &Generics::default(),
    );
    let signature = sigs.traits.get(id)?;
    let own_predicates = sigs.trait_predicates.get(id).map_or(&[][..], |p| p);
    // Associated-family declaration equalities have their own binders. Only
    // header bindings can be mapped from this header's original syntax.
    let projections = &signature.header_projections;
    let mut errors = Vec::new();
    let self_ty = Ty::param(0, kw::SelfUpper);
    let mut written: Vec<_> = data
        .supertraits
        .iter()
        .cloned()
        .map(|bound| flux_hir::WherePredicate {
            ty: TypeRef::Path(Path::single(kw::SelfUpper)),
            ty_range: bound.range,
            bound,
        })
        .collect();
    let mut predicates: Vec<_> = signature
        .supertraits
        .iter()
        .take(written.len())
        .map(|tr| tr.with_self(self_ty))
        .collect();
    let mut next_super = written.len();
    let mut next_own = 0;
    let mut own_indices = Vec::new();
    let mut bounds = vec![flux_solve::traits::trait_self_predicate(items, id)];
    bounds.extend_from_slice(own_predicates);
    let bounds = flux_solve::traits::elaborate(sigs, &bounds);
    let scope = TypeScope {
        self_ty: Some(self_ty),
        generics: &generics,
        bounds: &bounds,
        defaults: Some(&sigs.trait_defaults),
        struct_fields: Some(&sigs.structs),
        ..TypeScope::default()
    };
    for predicate in &data.generics.predicates {
        let ty = crate::resolve_type(
            items,
            data.loc.module,
            &predicate.ty,
            scope,
            predicate.ty_range,
            &mut errors,
        );
        let resolved = if ty == self_ty {
            let resolved = signature.supertraits.get(next_super)?.with_self(self_ty);
            next_super += 1;
            resolved
        } else {
            let resolved = *own_predicates.get(next_own)?;
            next_own += 1;
            own_indices.push(predicates.len());
            resolved
        };
        predicates.push(resolved);
        written.push(predicate.clone());
    }
    if next_super != signature.supertraits.len() || next_own != own_predicates.len() {
        return None;
    }
    let schema = Generics {
        predicates: written.into(),
        ..Generics::default()
    };
    let owner_count = names.len() as u32;
    let mut walker = Walker::new(items, data.loc.module, names);
    walker.scope = scope;
    // An equality such as `Iterator<Item = Self::Component>` uses the
    // declaring trait's lifetime arguments for an implicit Self projection.
    walker.self_projection_owner = Some((id, (0..owner_count).map(Region::Param).collect()));
    walker.add_projection_bounds(&schema);
    let rows = bound_regions_with_walker(
        items,
        &schema,
        &predicates,
        projections,
        &mut errors,
        &mut walker,
        None,
    );
    if !errors.is_empty()
        || rows.0.len() != predicates.len()
        || rows.1.len() != predicates.len()
        || rows.2.len() != projections.len()
    {
        return None;
    }
    Some(TraitBoundRegions {
        schema,
        predicates,
        subjects: rows.0,
        traits: rows.1,
        projections: rows.2,
        own_indices,
    })
}

/// The slots of the types `generics`' bounds are on, as `predicates`
/// lists them, and of what they say associated types are, as
/// `projections` does (those that resolved, in order), with the
/// lifetimes `names` and the type parameters `type_names` in scope;
/// none where they cannot be matched, which only errors cause.
#[allow(clippy::too_many_arguments)]
fn bound_regions(
    items: &ItemTree,
    module: ModuleId,
    generics: &Generics,
    names: &[Option<Symbol>],
    type_names: &[Symbol],
    predicates: &[crate::Predicate],
    projections: &[crate::traits::Projection],
    errors: &mut Vec<(TextRange, String)>,
) -> (Tables, Box<[TraitRefRegions]>, Tables) {
    let mut walker = Walker::new(items, module, names.to_vec());
    walker.scope = TypeScope {
        generics: type_names,
        ..TypeScope::default()
    };
    walker.add_projection_bounds(generics);
    bound_regions_with_walker(
        items,
        generics,
        predicates,
        projections,
        errors,
        &mut walker,
        None,
    )
}

/// Method bounds use the same selected associated-type rows as their inputs
/// and outputs. Reconstructing a fresh walker here would erase inherited
/// `Self::Item` lifetimes inside callable argument tuples.
fn bound_regions_with_walker(
    items: &ItemTree,
    generics: &Generics,
    predicates: &[crate::Predicate],
    projections: &[crate::traits::Projection],
    errors: &mut Vec<(TextRange, String)>,
    walker: &mut Walker<'_>,
    output_elision: Option<Elided>,
) -> (Tables, Box<[TraitRefRegions]>, Tables) {
    let output_region = match output_elision.as_ref() {
        Some(Elided::Is(region)) => Some(*region),
        _ => None,
    };
    walker.elided = output_elision.unwrap_or(Elided::NotAllowed);
    let written = &generics.predicates;
    // Resolution omits invalid predicates. Their remaining projection rows
    // cannot be paired with source indices after such an omission.
    if predicates.len() != written.len() {
        return (Box::default(), Box::default(), Box::default());
    }
    let selfs: Tables = if predicates.len() == written.len() {
        written
            .iter()
            .zip(predicates)
            .map(|(w, p)| {
                let saved = enter_bound_binder(walker, &w.bound);
                let row = walker.regions(&w.ty, p.self_ty);
                walker.late_names = saved;
                row
            })
            .collect()
    } else {
        Box::default()
    };
    let traits: Box<[TraitRefRegions]> = if predicates.len() == written.len() {
        written
            .iter()
            .zip(predicates)
            .map(|(w, p)| {
                let bound_scope=enter_bound_binder(walker,&w.bound);
                let outer_count = w.bound.bound_lifetimes.len() as u32;
                let last = w.bound.path.segments.len().saturating_sub(1);
                let args = w.bound.path.args(last);
                let mut lifetimes = Vec::new();
                if let Some(region) = output_region
                    && args.is_none_or(|a| a.lifetimes.is_empty())
                {
                    let count = items.traits[p.trait_ref.trait_].generics.lifetimes.len();
                    lifetimes.resize(count, region);
                } else {
                    walker.trait_lifetimes(&w.bound.path, p.trait_ref.trait_, false, &mut lifetimes);
                }
                let lifetimes = lifetimes.into();
                let fresh = walker.fresh.len();
                let outer = if args.is_some_and(|a| a.parenthesized) {
                    Some(std::mem::replace(
                        &mut walker.elided,
                        Elided::Fresh,
                    ))
                } else {
                    None
                };
                let late_names = args.filter(|args|args.parenthesized).map(|args| enter_fn_binder(walker, args, p.trait_ref.args.first().copied()));
                // The binder probe may walk anonymous aliases too. The real
                // input walk must start with the same fresh-region namespace.
                walker.fresh.truncate(fresh);
                let mut types: Vec<Box<[Region]>> = p
                    .trait_ref
                    .args
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| match args.and_then(|a| a.types.get(i)) {
                        Some(t) => walker.regions(t, ty),
                        None if ty == p.self_ty && trait_default_self(items, p.trait_ref.trait_, i) => walker.regions(&w.ty, ty),
                        None => {
                            if slots(items, ty) != 0 {
                                walker.errors.push((w.bound.range, "lifetimes in default trait type arguments are not supported yet".to_owned()));
                            }
                            vec![Region::Erased; slots(items, ty)].into()
                        },
                    })
                    .collect();
                if let Some(outer) = outer {
                    let first_fresh = walker.names.len() + fresh;
                    for row in &mut types {
                        let mut positions = rustc_hash::FxHashMap::default();
                        for (position, region) in row.iter_mut().enumerate() {
                            if let Region::Param(index) = *region
                                && index as usize >= first_fresh {
                                let first = *positions.entry(index).or_insert(position as u32);
                                *region = Region::Late(outer_count + first);
                            }
                        }
                    }
                    walker.fresh.truncate(fresh);
                    walker.elided = outer;
                }
                if let Some(names) = late_names { walker.late_names = names; }
                let associated_inputs = associated_binding_inputs(walker, args);
                walker.late_names=bound_scope;
                let bound = if outer_count == 0 {
                    0
                } else {
                    types.iter().flatten().filter_map(|region| match region {
                        Region::Late(index) => index.checked_add(1),
                        _ => None,
                    }).max().unwrap_or(outer_count).max(outer_count)
                };
                TraitRefRegions {
                    associated_inputs,
                    bound,
                    lifetimes,
                    args: types.into(),
                }
            })
            .collect()
    } else {
        Box::default()
    };
    // Distinct written input domains cannot select a unique erased goal.
    // Compare binders by first occurrence, so alpha-equivalent bounds agree.
    let canonical_inputs = |index: usize| {
        let table = &traits[index];
        let mut bound = rustc_hash::FxHashMap::default();
        selfs[index]
            .iter()
            .chain(table.lifetimes.iter())
            .chain(table.args.iter().flatten())
            .map(|&region| match region {
                Region::Late(i) => {
                    let next = bound.len() as u32;
                    Region::Late(*bound.entry(i).or_insert(next))
                }
                other => other,
            })
            .collect::<Vec<_>>()
    };
    for (index, predicate) in predicates.iter().enumerate().take(traits.len()) {
        if crate::fn_trait_kind(items, predicate.trait_ref.trait_).is_some() {
            continue;
        }
        if (0..index).any(|previous| {
            predicates[previous] == *predicate
                && canonical_inputs(previous) != canonical_inputs(index)
        }) {
            errors.push((
                written[index].bound.range,
                "ambiguous trait lifetime arguments".to_owned(),
            ));
        }
    }
    errors.append(&mut walker.errors);
    let bindings = written_projection_bindings(generics);
    let mut tables: Vec<Box<[Region]>> = Vec::with_capacity(projections.len());
    let mut table_owners = Vec::with_capacity(projections.len());
    let mut table_family_inputs = Vec::with_capacity(projections.len());
    for ((b, args, bound, index), p) in bindings.zip(projections) {
        if b.name != p.alias.name {
            errors.append(&mut walker.errors);
            return (selfs, traits, Box::default());
        }
        let table = bound_projection_regions(walker, bound, b, args, p);
        if let Some(input) = traits.get(index)
            && input.bound != 0
            && table.iter().any(|region| {
                // Whole-family equalities also bind the family arguments.
                matches!(region, Region::Late(i) if *i >= p.alias.family_lifetimes)
                    && !selfs[index]
                        .iter()
                        .chain(input.lifetimes.iter())
                        .chain(input.args.iter().flat_map(|row| row.iter()))
                        .any(|r| r == region)
            })
        {
            errors.push((
                b.ty_range,
                "associated type binding references a lifetime absent from trait inputs".into(),
            ));
        }
        let family_index = table_owners.iter().filter(|&&owner| owner == index).count();
        let family = traits[index]
            .associated_inputs
            .get(family_index)
            .map_or(&[][..], |row| &**row);
        let normalize_occurrence = |input: usize, family: &[Region], output: &[Region]| {
            let mut binders = rustc_hash::FxHashMap::default();
            selfs[input]
                .iter()
                .chain(traits[input].lifetimes.iter())
                .chain(traits[input].args.iter().flatten())
                .chain(family)
                .chain(output)
                .map(|&r| match r {
                    Region::Late(i) => {
                        let next = binders.len() as u32;
                        Region::Late(*binders.entry(i).or_insert(next))
                    }
                    r => r,
                })
                .collect::<Vec<_>>()
        };
        // Preserve the source predicate index for every binding, including
        // several bindings on one predicate.
        for (((known, row), &owner), &known_family) in projections
            .iter()
            .zip(&tables)
            .zip(&table_owners)
            .zip(&table_family_inputs)
        {
            if known.alias == p.alias
                && (known.ty == p.ty || p.alias.family_lifetimes != 0)
                && normalize_occurrence(owner, known_family, row)
                    != normalize_occurrence(index, family, &table)
            {
                errors.push((
                    b.ty_range,
                    "ambiguous associated type lifetime arguments".into(),
                ));
            }
        }
        table_owners.push(index);
        table_family_inputs.push(family);
        tables.push(table);
    }
    if tables.len() != projections.len() {
        errors.append(&mut walker.errors);
        return (selfs, traits, Box::default());
    }
    let fixed = fixed_family_equalities(generics, projections, &traits);
    if !fixed.is_empty() {
        let assumptions = fixed_family_outlives(generics, &walker.names);
        for (index, (predicate, regions)) in predicates.iter().zip(&traits).enumerate() {
            let exact = |ty, row| fixed_family_occurrences(items, ty, row, &fixed, &assumptions);
            if !exact(predicate.self_ty, &selfs[index])
                || predicate
                    .trait_ref
                    .args
                    .iter()
                    .zip(&regions.args)
                    .any(|(&ty, row)| !exact(ty, row))
            {
                errors.push((
                    written[index].bound.range,
                    "associated family arguments do not match the equality bound".into(),
                ));
            }
        }
    }
    errors.append(&mut walker.errors);
    (selfs, traits, tables.into())
}

fn fixed_family_equalities<'a>(
    generics: &Generics,
    projections: &[crate::Projection],
    traits: &'a [TraitRefRegions],
) -> Vec<(crate::AliasTy, &'a [Region])> {
    if !projections
        .iter()
        .any(|projection| projection.alias.family_lifetimes != 0)
    {
        return Vec::new();
    }
    let mut counts = vec![0; traits.len()];
    written_projection_bindings(generics)
        .zip(projections)
        .filter_map(|((_, _, _, owner), projection)| {
            let index = counts.get_mut(owner)?;
            let position = *index;
            *index += 1;
            let rows = traits.get(owner)?;
            let family = rows.associated_inputs.get(position)?;
            (!family.is_empty() && rows.bound == 0).then_some((projection.alias, family.as_ref()))
        })
        .collect()
}

fn fixed_family_outlives(generics: &Generics, names: &[Option<Symbol>]) -> Vec<Outlives<Region>> {
    let name = |lifetime: flux_hir::LifetimeRef| {
        if lifetime.is_static() {
            Some(Region::Static)
        } else {
            names
                .iter()
                .position(|&name| name == Some(lifetime.name))
                .map(|index| Region::Param(index as u32))
        }
    };
    generics
        .outlives
        .iter()
        .filter_map(|bound| Some(Outlives::Region(name(bound.longer)?, name(bound.shorter)?)))
        .collect()
}

fn fixed_family_occurrences(
    items: &ItemTree,
    ty: Ty,
    row: &[Region],
    equalities: &[(crate::AliasTy, &[Region])],
    assumptions: &[Outlives<Region>],
) -> bool {
    if !ty.has_aliases() {
        return true;
    }
    if let TyKind::Alias(alias) = ty.kind() {
        if !has_projection_inputs(items, alias) {
            return true;
        }
        let owner = alias.owner_lifetimes as usize;
        let family = owner + alias.args.iter().map(|&ty| slots(items, ty)).sum::<usize>();
        let after_family = family + alias.family_lifetimes as usize;
        if let Some((_, expected)) = equalities.iter().find(|(known, _)| *known == alias)
            && !row.get(family..after_family).is_some_and(|actual| {
                actual.len() == expected.len()
                    && actual.iter().zip(*expected).all(|(&actual, &expected)| {
                        actual == expected
                            || (outlives_known(Outlives::Region(actual, expected), assumptions)
                                && outlives_known(Outlives::Region(expected, actual), assumptions))
                    })
            })
        {
            return false;
        }
    }
    if matches!(ty.kind(), TyKind::Closure(..) | TyKind::FnDef(_)) {
        return true;
    }
    split_row(items, ty, row).is_some_and(|(_, types)| {
        types
            .into_iter()
            .all(|(ty, row)| fixed_family_occurrences(items, ty, row, equalities, assumptions))
    })
}

fn written_projection_bindings(
    generics: &Generics,
) -> impl Iterator<
    Item = (
        &flux_hir::AssocBinding,
        Option<&flux_hir::GenericArgs>,
        &flux_hir::Bound,
        usize,
    ),
> {
    generics
        .predicates
        .iter()
        .enumerate()
        .flat_map(|(index, predicate)| {
            let path = &predicate.bound.path;
            let args = path.args(path.segments.len().saturating_sub(1));
            args.map_or(&[][..], |args| &args.bindings)
                .iter()
                .map(move |binding| (binding, args, &predicate.bound, index))
        })
}

/// A trait argument's requirements must follow from the signature's own
/// bounds and input/self types. Do not turn its required WF into assumptions.
#[allow(clippy::too_many_arguments)]
fn check_trait_wf(
    items: &ItemTree,
    sigs: &Signatures,
    predicate: &crate::Predicate,
    env: &[crate::Predicate],
    self_regions: &[Region],
    regions: &TraitRefRegions,
    assumptions: &[Outlives<Region>],
    at: TextRange,
    errors: &mut Vec<(TextRange, String)>,
) {
    let Some((requirements, input_count)) =
        trait_requirements_with_input_count(items, sigs, predicate, self_regions, regions)
    else {
        errors.push((at, "cannot resolve trait lifetime requirements".to_owned()));
        return;
    };
    let inputs: Vec<(Ty, &[Region])> = std::iter::once((predicate.self_ty, self_regions))
        .chain(
            predicate
                .trait_ref
                .args
                .iter()
                .copied()
                .zip(regions.args.iter().map(|row| row.as_ref())),
        )
        .collect();
    check_outlives_requirements(
        items,
        sigs,
        requirements,
        input_count,
        &inputs,
        env,
        assumptions,
        at,
        errors,
    );
}

/// Prove each outlives requirement. The first `input_count` come from the
/// well-formedness of `inputs`, whose rows map their projections' occurrences.
#[allow(clippy::too_many_arguments)]
fn check_outlives_requirements(
    items: &ItemTree,
    sigs: &Signatures,
    requirements: Vec<Outlives<Region>>,
    input_count: usize,
    inputs: &[(Ty, &[Region])],
    env: &[crate::Predicate],
    assumptions: &[Outlives<Region>],
    at: TextRange,
    errors: &mut Vec<(TextRange, String)>,
) {
    let mut projection_occurrences = None;
    for (index, requirement) in requirements.into_iter().enumerate() {
        // A concrete associated type can satisfy the bound without a written
        // assumption. Only normalize types with no region slots: otherwise
        // selection must also reconstruct the output's lifetime mapping.
        let concrete = match requirement {
            Outlives::Type(ty, region) if slots(items, ty) == 0 => {
                let normalized = flux_solve::traits::normalize(items, sigs, &[], ty);
                normalized != ty
                    && (slots(items, normalized) == 0
                        || matches!(ty.kind(), TyKind::Alias(alias)
                            if selected::projection(items, sigs, alias, &[]).is_some_and(|row|
                                row.len() == slots(items, normalized)
                                    && row.iter().all(|r| *r == Region::Static))))
                    && outlives_type_components(items, sigs, normalized)
                        .into_iter()
                        .all(|component| {
                            outlives_known(Outlives::Type(component, region), assumptions)
                        })
            }
            _ => false,
        };
        // Region-free associated storage can inherit a static guarantee from
        // its declared output bounds. The owner must be available in this env;
        // an alias's erased spelling alone does not prove its contract.
        let declared_static = match requirement {
            Outlives::Type(ty, _) if slots(items, ty) == 0 => {
                let output_bound = match ty.kind() {
                    TyKind::Alias(alias)
                        if alias.family_args.is_empty() && alias.family_lifetimes == 0 =>
                    {
                        flux_solve::traits::in_env(
                            sigs,
                            env,
                            flux_solve::traits::alias_predicate(alias),
                        ) && sigs
                            .regions
                            .traits
                            .get(alias.trait_)
                            .is_some_and(|contract| {
                                contract.families.iter().any(|(name, family)| {
                                    *name == alias.name
                                        && family.outlives.is_empty()
                                        && family.bound_traits.is_empty()
                                        && family.output_outlives.contains(&Region::Static)
                                })
                            })
                    }
                    _ => false,
                };
                let selected_owner;
                let output_env = if let TyKind::Alias(alias) = ty.kind()
                    && alias
                        .template_args()
                        .iter()
                        .all(|&arg| is_closed_region_free(items, arg))
                    && selected::projection(items, sigs, alias, &[]).is_some()
                {
                    // A concrete, region-free owner can also be established
                    // by selecting its impl, independently of this bound.
                    selected_owner = [flux_solve::traits::alias_predicate(alias)];
                    &selected_owner[..]
                } else {
                    env
                };
                output_bound
                    || flux_solve::traits::alias_bounds(sigs, output_env, ty)
                        .iter()
                        .any(|bound| {
                            sigs.regions.traits.get(bound.trait_ref.trait_).is_some_and(
                                |contract| {
                                    contract.outlives.iter().any(|requirement| {
                                        matches!(requirement, Outlives::Type(ty, Region::Static)
                                if matches!(ty.kind(), TyKind::Param(param) if param.index == 0))
                                    })
                                },
                            )
                        })
            }
            _ => false,
        };
        if outlives_known(requirement, assumptions) || concrete || declared_static {
            continue;
        }
        if let Outlives::Type(ty, region) = requirement
            && matches!(ty.kind(), TyKind::Alias(_))
        {
            let proof = |row: &[Region]| {
                projection_inputs_outlive(items, sigs, env, ty, row, region, assumptions)
            };
            if slots(items, ty) == 0 {
                if proof(&[]) {
                    continue;
                }
            } else if index < input_count {
                let occurrences = projection_occurrences.get_or_insert_with(|| {
                    inputs
                        .iter()
                        .flat_map(|&(ty, row)| type_projection_outlives(items, sigs, ty, row))
                        .collect::<Vec<_>>()
                });
                let mut matching = occurrences
                    .iter()
                    .filter(|o| o.ty == ty && o.target == region)
                    .peekable();
                if matching.peek().is_some() && matching.all(|o| proof(&o.regions)) {
                    continue;
                }
            }
        }
        let message = match requirement {
            Outlives::Region(..) => "lifetime bound not satisfied",
            Outlives::Type(..) => "type does not fulfill the required lifetime",
        };
        if !errors.iter().any(|(r, m)| *r == at && m == message) {
            errors.push((at, message.to_owned()));
        }
    }
}

/// An abstract projection outlives a region if each input independently does.
/// Check the occurrence's actual rows and then its region-free type inputs.
fn projection_inputs_outlive(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[crate::Predicate],
    ty: Ty,
    row: &[Region],
    region: Region,
    assumptions: &[Outlives<Region>],
) -> bool {
    if row.len() != slots(items, ty)
        || row.iter().any(|&r| {
            r == Region::Erased || !outlives_known(Outlives::Region(r, region), assumptions)
        })
    {
        return false;
    }
    let mut pending = vec![ty];
    let mut seen = rustc_hash::FxHashSet::default();
    while let Some(ty) = pending.pop() {
        if !seen.insert(ty) || outlives_known(Outlives::Type(ty, region), assumptions) {
            continue;
        }
        let TyKind::Alias(alias) = ty.kind() else {
            return false;
        };
        let owner = flux_solve::traits::alias_predicate(alias);
        if !flux_solve::traits::holds(items, sigs, env, owner) {
            return false;
        }
        for &arg in alias.args.iter().chain(alias.family_args) {
            if slots(items, arg) != 0 || arg.has_error() || arg.has_infer() {
                return false;
            }
            pending.extend(outlives_type_components(items, sigs, arg));
        }
    }
    true
}

/// A method's region contract includes the trait's bounds on its type parameters.
fn assume_trait_method_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    trait_: flux_hir::TraitId,
    outlives: &mut Vec<Outlives<Region>>,
) {
    let predicates = sigs.trait_predicates.get(trait_).map_or(&[][..], |p| p);
    if !predicates.is_empty()
        && let Some((_, bounds, _)) = trait_bound_regions(items, sigs, trait_)
        && predicates.len() == bounds.len()
    {
        assume_bound_self_outlives(items, sigs, predicates, &bounds, outlives);
    }
}

fn assume_bound_self_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    predicates: &[crate::Predicate],
    traits: &[TraitRefRegions],
    assumptions: &mut Vec<Outlives<Region>>,
) {
    // Elaborating a trait bound may assume the trait's bounds on its
    // abstract Self, including a wrapper whose type has no occurrence
    // regions to distinguish. Bounds on the other arguments remain obligations.
    for (predicate, regions) in predicates.iter().zip(traits) {
        if !matches!(
            predicate.self_ty.kind(),
            TyKind::Param(_) | TyKind::Alias(_)
        ) && slots(items, predicate.self_ty) != 0
        {
            continue;
        }
        let trait_ = predicate.trait_ref.trait_;
        if sigs.regions.traits.get(trait_).is_none_or(|declaration| {
            declaration.outlives.is_empty() && declaration.supertraits.is_empty()
        }) {
            continue;
        }
        let mut pending = vec![(trait_, regions.lifetimes.clone())];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some((trait_, lifetimes)) = pending.pop() {
            if !seen.insert((trait_, lifetimes.clone())) {
                continue;
            }
            let Some(declaration) = sigs.regions.traits.get(trait_) else {
                continue;
            };
            let map = |region| match region {
                Region::Param(index) => lifetimes
                    .get(index as usize)
                    .copied()
                    .unwrap_or(Region::Erased),
                region => region,
            };
            for &bound in &declaration.outlives {
                if let Outlives::Type(ty, region) = bound
                    && matches!(ty.kind(), TyKind::Param(p) if p.index == 0)
                    && let region @ (Region::Param(_) | Region::Static) = map(region)
                {
                    outlives_params(items, sigs, predicate.self_ty, region, assumptions);
                }
            }
            // A supertrait has the same Self and supplies its own lifetime
            // arguments. Quantified placeholders stay within that bound.
            for (bound, rows) in sigs.traits[trait_]
                .supertraits
                .iter()
                .zip(declaration.supertraits.iter())
            {
                pending.push((
                    bound.trait_,
                    rows.lifetimes.iter().copied().map(map).collect(),
                ));
            }
        }
    }
    dedup(assumptions);
}

#[allow(clippy::too_many_arguments)]
fn check_bound_wf(
    items: &ItemTree,
    sigs: &Signatures,
    generics: &Generics,
    predicates: &[crate::Predicate],
    environment: Option<&[crate::Predicate]>,
    selfs: &[Box<[Region]>],
    traits: &[TraitRefRegions],
    assumptions: &mut Vec<Outlives<Region>>,
    errors: &mut Vec<(TextRange, String)>,
) {
    assume_bound_self_outlives(items, sigs, predicates, traits, assumptions);
    let mut env = None;
    for (((written, predicate), self_regions), regions) in generics
        .predicates
        .iter()
        .zip(predicates)
        .zip(selfs)
        .zip(traits)
    {
        // Parenthesized Fn bounds bind their input regions themselves.
        let last = written.bound.path.segments.len().saturating_sub(1);
        if written
            .bound
            .path
            .args(last)
            .is_some_and(|a| a.parenthesized)
        {
            continue;
        }
        // The quantified subject and trait arguments are well formed inside
        // their binder, just as callback inputs are. Keep assumptions scoped to this
        // occurrence: `for<'a> &'a T: Trait` does not make T globally static.
        let scoped;
        let bound_assumptions = if regions.bound != 0 {
            let mut local = assumptions.clone();
            for (&ty, row) in std::iter::once((&predicate.self_ty, self_regions))
                .chain(predicate.trait_ref.args.iter().zip(regions.args.iter()))
            {
                implied_outlives_with_static(
                    items,
                    sigs,
                    ty,
                    row,
                    Some(Region::Static),
                    &mut local,
                );
            }
            if let Some(declaration) = sigs.regions.traits.get(predicate.trait_ref.trait_) {
                for bound in &declaration.outlives {
                    if let Outlives::Type(ty, region) = *bound
                        && matches!(ty.kind(), TyKind::Param(p) if p.index == 0)
                    {
                        let region = match region {
                            Region::Param(i) => regions
                                .lifetimes
                                .get(i as usize)
                                .copied()
                                .unwrap_or(Region::Erased),
                            region => region,
                        };
                        local.push(Outlives::Type(predicate.self_ty, region));
                    }
                }
            }
            scoped = local;
            &scoped
        } else {
            &*assumptions
        };
        check_trait_wf(
            items,
            sigs,
            predicate,
            env.get_or_insert_with(|| {
                flux_solve::traits::elaborate(sigs, environment.unwrap_or(predicates))
            }),
            self_regions,
            regions,
            bound_assumptions,
            written.bound.range,
            errors,
        );
    }
}

/// Reachability through explicit and implied signature bounds. Erased regions
/// have an earlier resolution diagnostic and cannot cause useful follow-ups.
pub(crate) fn outlives_known(
    requirement: Outlives<Region>,
    assumptions: &[Outlives<Region>],
) -> bool {
    let reaches = |a, b| {
        let mut seen = vec![a];
        let mut next = 0;
        while next < seen.len() {
            let a = seen[next];
            if a == b || a == Region::Static && b != Region::Static {
                return true;
            }
            for bound in assumptions {
                if let Outlives::Region(x, y) = *bound
                    && x == a
                    && !seen.contains(&y)
                {
                    seen.push(y);
                }
            }
            next += 1;
        }
        false
    };
    match requirement {
        Outlives::Region(a, b) => a == Region::Erased || b == Region::Erased || reaches(a, b),
        Outlives::Type(ty, b) => {
            b == Region::Erased
                || assumptions
                    .iter()
                    .any(|p| matches!(*p, Outlives::Type(t, a) if t == ty && reaches(a, b)))
        }
    }
}

/// A non-callable higher-ranked equality shares its predicate's binder.
fn bound_projection_regions(
    walker: &mut Walker<'_>,
    bound: &flux_hir::Bound,
    binding: &flux_hir::AssocBinding,
    args: Option<&flux_hir::GenericArgs>,
    projection: &crate::traits::Projection,
) -> Box<[Region]> {
    let old = enter_bound_binder(walker, bound);
    let table = projection_regions(walker, binding, args, projection);
    walker.late_names = old;
    table
}

/// A parenthesized `Fn` bound has its own elision scope, including when
/// it occurs in an opaque return type rather than a generic predicate.
fn projection_regions(
    walker: &mut Walker<'_>,
    binding: &flux_hir::AssocBinding,
    args: Option<&flux_hir::GenericArgs>,
    projection: &crate::traits::Projection,
) -> Box<[Region]> {
    let Some(args) = args.filter(|a| a.parenthesized) else {
        return walker.regions(&binding.ty, projection.ty);
    };
    let outer = std::mem::replace(&mut walker.elided, Elided::Is(Region::Erased));
    let outer_count = walker.late_names.len() as u32;
    let late_names = enter_fn_binder(walker, args, projection.alias.args.get(1).copied());
    let mut table = walker.regions(&binding.ty, projection.ty).to_vec();
    if table.contains(&Region::Erased)
        && let (Some(TypeRef::Tuple(inputs)), Some(input_ty)) =
            (args.types.first(), projection.alias.args.get(1))
        && let TyKind::Tuple(types) = input_ty.kind()
    {
        // An elided output is the only lifetime written or elided in the
        // inputs. An elided one is late-bound, at its input slot.
        let first = walker.fresh.len();
        walker.elided = Elided::Fresh;
        let mut row = Vec::new();
        let mut candidates = Vec::new();
        for (input, &ty) in inputs.iter().zip(types) {
            let start = walker.fresh.len();
            row.extend(walker.regions(input, ty));
            candidates.extend(walker.elision_candidates(input, start..walker.fresh.len()));
        }
        walker.fresh.truncate(first);
        let late = |r| match r {
            Region::Param(i) if i as usize >= walker.names.len() + first => row
                .iter()
                .position(|&slot| slot == r)
                .map(|slot| Region::Late(outer_count + slot as u32)),
            r => Some(r),
        };
        if let [only] = candidates[..]
            && let Some(only) = late(only)
        {
            for r in &mut table {
                if *r == Region::Erased {
                    *r = only;
                }
            }
        } else {
            walker
                .errors
                .push((binding.ty_range, "missing lifetime specifier".to_owned()));
        }
    }
    walker.elided = outer;
    walker.late_names = late_names;
    table.into()
}

fn enter_bound_binder(walker: &mut Walker<'_>, bound: &flux_hir::Bound) -> Vec<(Symbol, u32)> {
    let old = std::mem::take(&mut walker.late_names);
    walker.late_names = bound
        .bound_lifetimes
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i as u32))
        .collect();
    old
}

/// Map each explicit binder to its first slot in the input tuple. Repeated
/// occurrences then use that same slot, including inside invariant ADTs.
fn enter_fn_binder(
    walker: &mut Walker<'_>,
    args: &flux_hir::GenericArgs,
    input: Option<Ty>,
) -> Vec<(Symbol, u32)> {
    let old = walker.late_names.clone();
    if args.bound_lifetimes.is_empty() {
        return old;
    }
    let outer_count = old.len();
    walker.late_names.extend(
        args.bound_lifetimes
            .iter()
            .enumerate()
            .map(|(i, &name)| (name, (outer_count + i) as u32)),
    );
    if let (Some(written), Some(input)) = (args.types.first(), input) {
        let table = walker.regions(written, input);
        for (i, (_, slot)) in walker.late_names.iter_mut().enumerate().skip(outer_count) {
            *slot = table
                .iter()
                .position(|&r| r == Region::Late(i as u32))
                .map_or(u32::MAX, |j| (outer_count + j) as u32);
        }
    }
    old
}

/// The lifetimes of `function`'s opaque types, with `walker` past its
/// parameters (so with the lifetimes elided there) and set up for its
/// return type: those each captures, all in edition 2024 or those appearing
/// in older-edition bounds unless `use<..>` lists them, its `+ 'a` bounds, and what
/// its bounds say associated types are (`Item = &'a T`, with lifetimes
/// elided as in the return type), whose resolved bounds are `sigs`.
fn opaque_regions(
    id: flux_hir::FunctionId,
    function: &flux_hir::Function,
    signatures: &Signatures,
    sigs: &mut [crate::OpaqueSig],
    walker: &mut Walker<'_>,
) -> Vec<OpaqueRegions> {
    let all = walker.names.len() + walker.fresh.len();
    let mut out = Vec::new();
    let saved_opaque_self = walker.scope.opaque_self;
    for (i, decl) in function.opaques.iter().enumerate() {
        walker.scope.opaque_self = Some(Ty::param(walker.scope.generics.len() as u32, decl.name));
        let mut outlives: Box<[Region]> = decl
            .lifetimes
            .iter()
            .map(|&l| walker.named(l))
            .filter(|&r| r != Region::Erased)
            .collect();
        let mut bounds = Vec::new();
        if let Some(sig) = sigs.get_mut(i) {
            // Nested outputs are collected before the bound naming them.
            // Their type and the written occurrence use the same capture row.
            for p in &mut sig.projections {
                p.ty = p.ty.map_opaques(&mut |o| {
                    let lifetimes = if o.function == id {
                        walker
                            .opaque_captures
                            .get(o.index as usize)
                            .map_or(o.lifetimes, |captures| captures.len() as u32)
                    } else {
                        o.lifetimes
                    };
                    Ty::opaque(crate::OpaqueTy { lifetimes, ..o })
                });
            }
            if sig.bound_origins.len() != sig.predicates.len() {
                walker
                    .errors
                    .push((decl.range, "invalid opaque bound metadata".into()));
            }
            for (&origin, &predicate) in sig.bound_origins.iter().zip(&sig.predicates) {
                let Some(written) = decl.predicates.get(origin as usize) else {
                    walker
                        .errors
                        .push((decl.range, "invalid opaque bound origin".into()));
                    continue;
                };
                // Reuse the ordinary bound walker with the exact written
                // occurrence, including a projected bound's subject.
                let generics = Generics {
                    predicates: Box::new([written.clone()]),
                    ..Generics::default()
                };
                let saved_elided = walker.elided.clone();
                let mut errors = Vec::new();
                let (subjects, rows, _) = bound_regions_with_walker(
                    walker.items,
                    &generics,
                    &[predicate],
                    &[],
                    &mut errors,
                    walker,
                    Some(saved_elided.clone()),
                );
                walker.elided = saved_elided;
                walker.errors.extend(errors);
                if let (Some(subject), Some(regions)) =
                    (subjects.into_vec().pop(), rows.into_vec().pop())
                {
                    bounds.push(OpaqueBoundRegions {
                        origin,
                        predicate,
                        subject,
                        regions,
                    });
                }
            }
        }
        let mut list = Vec::new();
        let generics = Generics::default();
        check_bounds(
            walker.items,
            walker.module,
            &generics,
            decl.predicates.iter().map(|written| &written.bound),
            false,
            true,
            &mut list,
        );
        // Elided lifetimes are allowed in what they say associated types
        // are, as in the return type.
        list.retain(|(_, message)| !message.starts_with("`&` without an explicit lifetime name"));
        walker.errors.append(&mut list);
        let mut projections: Vec<Box<[Region]>> = Vec::new();
        if let Some(sig) = sigs.get(i) {
            let bindings = decl
                .predicates
                .iter()
                .enumerate()
                .flat_map(|(origin, written)| {
                    let b = &written.bound;
                    let last = b.path.segments.len().saturating_sub(1);
                    let args = b.path.args(last);
                    args.map_or(&[][..], |a| &a.bindings)
                        .iter()
                        .map(move |binding| (binding, args, b, origin))
                });
            for ((b, args, bound, origin), p) in bindings.zip(sig.projections.iter()) {
                if b.name != p.alias.name {
                    break;
                }
                let table = bound_projection_regions(walker, bound, b, args, p);
                if let Some(input) = bounds.iter().find(|b| b.origin as usize == origin)
                    && input.regions.bound != 0
                    && table.iter().any(|region| {
                        matches!(region, Region::Late(_))
                            && !input
                                .regions
                                .lifetimes
                                .iter()
                                .chain(input.regions.args.iter().flatten())
                                .chain(&input.subject)
                                .any(|r| r == region)
                    })
                {
                    walker.errors.push((
                        b.ty_range,
                        "associated type binding references a lifetime absent from trait inputs"
                            .into(),
                    ));
                }
                projections.push(table);
            }
            if projections.len() != sig.projections.len() {
                projections.clear();
            }
        }
        let mut projection_bounds = Vec::new();
        for written in &decl.type_outlives {
            let target = walker.named(written.lifetime);
            let ty = crate::resolve_type(
                walker.items,
                walker.module,
                &written.ty,
                walker.scope,
                written.ty_range,
                &mut walker.errors,
            );
            if matches!(ty.kind(), TyKind::Alias(_)) && target != Region::Erased {
                let regions = walker.regions(&written.ty, ty);
                projection_bounds.push(ProjectionOutlives {
                    ty,
                    regions,
                    target,
                });
            }
        }
        let captures: Box<[Region]> = match &decl.captures {
            None if decl.edition == flux_syntax::Edition::E2024
                || matches!(function.owner, Some(flux_hir::Owner::Trait(_)))
                || matches!(function.owner, Some(flux_hir::Owner::Impl(owner)) if walker.items.impls[owner].trait_.is_some())
                || (function.is_async && i + 1 == function.opaques.len()) =>
            {
                (0..all as u32).map(Region::Param).collect()
            }
            None => {
                let mut mentioned = outlives.to_vec();
                mentioned.extend(projections.iter().flatten().copied());
                for bound in &projection_bounds {
                    mentioned.push(bound.target);
                    mentioned.extend(bound.regions.iter().copied());
                }
                for bound in &bounds {
                    mentioned.extend(bound.subject.iter().copied());
                    mentioned.extend(bound.regions.lifetimes.iter().copied());
                    mentioned.extend(bound.regions.args.iter().flatten().copied());
                }
                // Older editions capture lifetimes occurring in these bounds,
                // not unrelated inputs or the method receiver. Type and const
                // parameters remain in OpaqueTy's ordinary generic arguments.
                (0..all as u32)
                    .map(Region::Param)
                    .filter(|r| mentioned.contains(r))
                    .collect()
            }
            Some(list) => {
                let mut captures = Vec::new();
                for capture in list.iter() {
                    let flux_hir::UseCapture::Lifetime(l) = *capture else {
                        continue;
                    };
                    if l.is_static() {
                        walker.errors.push((
                            l.range,
                            format!(
                                "expected lifetime parameter in `use<...>` precise captures list, found `{}`",
                                l.name
                            ),
                        ));
                        continue;
                    }
                    let r = walker.named(l);
                    if r != Region::Erased && !captures.contains(&r) {
                        captures.push(r);
                    }
                }
                captures.into()
            }
        };
        // A bound such as `impl Command` can promise static storage through
        // the trait's Self contract. Older edition capture sets still come
        // from the written lifetime occurrences.
        if let Some(sig) = sigs.get(i)
            && let Some(first) = sig.predicates.first()
            && flux_solve::traits::elaborate(signatures, &sig.predicates)
                .into_iter()
                .any(|predicate| {
                    predicate.self_ty == first.self_ty
                        && trait_requires_static_self(signatures, predicate.trait_ref.trait_)
                })
        {
            outlives = Box::new([Region::Static]);
        }
        walker.opaque_captures.push(captures.clone());
        out.push(OpaqueRegions {
            bounds: bounds.into(),
            captures,
            outlives,
            projection_bounds: projection_bounds.into(),
            projections: projections.into(),
        });
    }
    walker.scope.opaque_self = saved_opaque_self;
    out
}

fn dedup<T: PartialEq>(list: &mut Vec<T>) {
    let mut i = 0;
    while i < list.len() {
        if list[..i].contains(&list[i]) {
            list.remove(i);
        } else {
            i += 1;
        }
    }
}

/// Reconstruct the owner bounds before admission trusts their table.
pub(super) fn trait_outlives_contract(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::TraitId,
) -> Option<Box<[Outlives<Region>]>> {
    let mut written = written_trait_outlives(items, sigs, id)?;
    if items.traits[id].generics.lifetimes.is_empty() && !has_static_self_bound(&written) {
        let mut pending = vec![id];
        let mut seen = rustc_hash::FxHashSet::default();
        // Follow the same lifetimeless edges used to populate the saved
        // table, proving the bound from the ancestor's declaration.
        while let Some(next) = pending.pop() {
            if !seen.insert(next) || !items.traits[next].generics.lifetimes.is_empty() {
                continue;
            }
            if next != id
                && written_trait_outlives(items, sigs, next)
                    .is_some_and(|bounds| has_static_self_bound(&bounds))
            {
                written.push(Outlives::Type(Ty::param(0, kw::SelfUpper), Region::Static));
                break;
            }
            if let Some(signature) = sigs.traits.get(next) {
                pending.extend(signature.supertraits.iter().map(|edge| edge.trait_));
            }
        }
    }
    Some(written.into_boxed_slice())
}

fn written_trait_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    id: flux_hir::TraitId,
) -> Option<Vec<Outlives<Region>>> {
    let declaration = items.traits.get(id)?;
    let names: Vec<_> = own_names(&declaration.generics).map(|n| n.name).collect();
    let generics = crate::generic_names(
        items,
        Some(flux_hir::Owner::Trait(id)),
        &Generics::default(),
    );
    let mut out = Vec::new();
    let mut errors = Vec::new();
    bounds_outlives(
        items,
        sigs,
        declaration.loc.module,
        &declaration.generics,
        &names,
        TypeScope {
            generics: &generics,
            self_ty: Some(Ty::param(0, kw::SelfUpper)),
            ..TypeScope::default()
        },
        None,
        &mut out,
        None,
        &mut errors,
    );
    dedup(&mut out);
    errors.is_empty().then_some(out)
}

/// The lifetime bounds of `generics` (`'a: 'b`, `T: 'a`), with the
/// lifetimes `names` and the type parameters and predicates in `scope`,
/// into `out`.
#[allow(clippy::too_many_arguments)]
fn bounds_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    module: ModuleId,
    generics: &Generics,
    names: &[Option<Symbol>],
    scope: TypeScope<'_>,
    self_regions: Option<&[Region]>,
    out: &mut Vec<Outlives<Region>>,
    mut projected: Option<&mut Vec<ProjectionOutlives>>,
    errors: &mut Vec<(TextRange, String)>,
) {
    let mut walker = Walker::new(items, module, names.to_vec());
    walker.self_regions = self_regions;
    walker.elided = Elided::NotAllowed;
    for p in generics.outlives.iter() {
        let a = walker.named(p.longer);
        let b = walker.named(p.shorter);
        if a != Region::Erased && b != Region::Erased {
            out.push(Outlives::Region(a, b));
        }
    }
    if generics.type_outlives.is_empty() {
        errors.append(&mut walker.errors);
        return;
    }
    // Type-outlives subjects can be associated projections. Resolve them
    // in the declaration's actual bound environment, just as its fields and
    // signature do, so `I::Item: 'a` retains the declaring trait identity.
    let declared;
    let predicates = if scope.bounds.is_empty() {
        let mut scratch = Vec::new();
        declared = crate::resolve_predicates(items, sigs, module, generics, scope, &mut scratch)
            .predicates;
        &declared
    } else {
        scope.bounds
    };
    let bounds = flux_solve::traits::elaborate(sigs, predicates);
    let scope = TypeScope {
        bounds: &bounds,
        ..scope
    };
    walker.scope = scope;
    if projected.is_some() {
        walker.signatures = Some(sigs);
    }
    walker.add_projection_bounds(generics);
    for p in generics.type_outlives.iter() {
        let r = walker.named(p.lifetime);
        let mut scratch = Vec::new();
        let ty = crate::resolve_type(items, module, &p.ty, scope, p.ty_range, &mut scratch);
        if has_projection_outlives_inputs(items, ty) {
            // An explicit bound may repeat a guarantee already made by the
            // associated type. Check the written occurrence before dropping
            // the redundant bound; an erased projection cannot stand in for
            // a different choice of owner lifetime.
            if scratch.is_empty()
                && r != Region::Erased
                && let TyKind::Alias(alias) = ty.kind()
            {
                let before = walker.errors.len();
                let row = walker.regions(&p.ty, ty);
                if walker.errors.len() == before
                    && row.len() == slots(items, ty)
                    && row
                        .iter()
                        .all(|r| matches!(r, Region::Static | Region::Param(_)))
                {
                    if projection_guarantees_outlives(items, sigs, alias, &row, r) {
                        continue;
                    }
                    if let Some(bounds) = projected.as_deref_mut() {
                        bounds.push(ProjectionOutlives {
                            ty,
                            regions: row,
                            target: r,
                        });
                        continue;
                    }
                }
            }
            errors.push((
                p.ty_range,
                "type-outlives bounds on lifetime-bearing projections are not supported yet".into(),
            ));
            continue;
        }
        let regions = walker.regions(&p.ty, ty);
        if r == Region::Erased {
            continue;
        }
        for a in stored_regions(items, ty, &regions) {
            if a != Region::Erased && a != r {
                out.push(Outlives::Region(a, r));
            }
        }
        let components = outlives_type_components(items, sigs, ty);
        let occurrences = if projected.is_some()
            && components
                .iter()
                .any(|&ty| has_projection_outlives_inputs(items, ty))
        {
            super::projection_outlives::stored_projection_outlives(items, sigs, ty, &regions, r)
        } else {
            Vec::new()
        };
        for component in components {
            if let Some(projected) = projected.as_deref_mut()
                && let mut matching = occurrences
                    .iter()
                    .filter(|bound| bound.ty == component && bound.target == r)
                    .peekable()
                && matching.peek().is_some()
                && matching.clone().all(|bound| {
                    bound
                        .regions
                        .iter()
                        .all(|r| matches!(r, Region::Static | Region::Param(_)))
                })
            {
                projected.extend(matching.cloned());
            } else {
                out.push(Outlives::Type(component, r));
            }
        }
    }
    errors.append(&mut walker.errors);
}

/// A projection can repeat its declaration's output bound on this exact
/// occurrence. An unchecked family prerequisite cannot supply that promise.
fn projection_guarantees_outlives(
    items: &ItemTree,
    sigs: &Signatures,
    alias: crate::AliasTy,
    row: &[Region],
    target: Region,
) -> bool {
    if row.len() != slots(items, Ty::alias(alias))
        || row
            .iter()
            .any(|r| !matches!(r, Region::Static | Region::Param(_)))
    {
        return false;
    }
    let Some((_, family)) = sigs
        .regions
        .traits
        .get(alias.trait_)
        .and_then(|owner| owner.families.iter().find(|(name, _)| *name == alias.name))
    else {
        return false;
    };
    let family_inputs = alias.args.iter().map(|&ty| slots(items, ty)).sum::<usize>();
    family.output_outlives.iter().any(|bound| match *bound {
        Region::Static => true,
        Region::Param(index) if index < alias.owner_lifetimes => {
            row.get(index as usize) == Some(&target)
        }
        Region::Param(index)
            if index < alias.owner_lifetimes + alias.family_lifetimes
                && family.outlives.is_empty()
                && family.bound_traits.is_empty() =>
        {
            row.get(family_inputs + index as usize) == Some(&target)
        }
        _ => false,
    })
}

/// Admit only projection arguments checked at the owner's method declarations.
fn method_checked_projection_arguments(declaration: &flux_hir::Trait) -> bool {
    // Every method, including unused required methods, has its owner's bound
    // selections checked by MIR's signature projection declaration pass.
    // Empty traits have no such proof site and retain the legacy gate.
    if declaration.functions.is_empty() || !declaration.supertraits.is_empty() {
        return false;
    }
    declaration.generics.predicates.iter().all(|predicate| {
        predicate.bound.bound_lifetimes.is_empty()
            && predicate.bound.path.args.iter().flatten().all(|args| {
                !args.parenthesized
                    && args.lifetimes.is_empty()
                    && args.bindings.is_empty()
                    && args.bounds.is_empty()
                    && args.types.iter().all(|ty| {
                        let mut named = Vec::new();
                        lifetimes_in(ty, &mut named);
                        named.is_empty()
                            || (named.iter().all(|name| name.is_static())
                                && matches!(ty, TypeRef::Path(path)
                                    if path.qself.as_ref().is_some_and(|owner| owner.trait_.is_some())
                                        && path.args.iter().all(Option::is_none)))
                    })
            })
    })
}

/// Preserve existing subset guards for type arguments and Fn bounds.
/// Lifetime arity comes from each trait declaration, not its erased types.
/// Quantified supertrait edges have their own region tables. Other untracked
/// associated bounds retain the existing representation guards.
fn check_bounds<'b>(
    items: &ItemTree,
    module: ModuleId,
    generics: &'b Generics,
    more: impl Iterator<Item = &'b flux_hir::Bound>,
    in_core: bool,
    tracked: bool,
    errors: &mut Vec<(TextRange, String)>,
) {
    for bound in generics.predicates.iter().map(|p| &p.bound).chain(more) {
        let tracked = tracked || !bound.bound_lifetimes.is_empty();
        if !tracked
            && bound.path.args.iter().all(Option::is_none)
            && let (Some(id), _) = items.resolve_trait(module, bound)
            && !items.traits[id].generics.lifetimes.is_empty()
        {
            errors.push((
                bound.range,
                "lifetimes in supertraits and associated type bounds are not supported yet"
                    .to_owned(),
            ));
        }
        for args in bound.path.args.iter().flatten() {
            let (trait_id, _) = items.resolve_trait(module, bound);
            let want = trait_id.map_or(0, |id| items.traits[id].generics.lifetimes.len());
            if !tracked && want != 0 {
                errors.push((
                    bound.range,
                    "lifetimes in supertraits and associated type bounds are not supported yet"
                        .to_owned(),
                ));
            }
            // Tracked bounds are resolved, including names and arity, by
            // `bound_regions`. Untracked bounds must not silently erase them.
            if !tracked && let Some(id) = trait_id {
                let names = generics.lifetimes.iter().map(|l| Some(l.name)).collect();
                let mut walker = Walker::new(items, module, names);
                walker.elided = Elided::NotAllowed;
                walker.trait_lifetimes(&bound.path, id, false, &mut Vec::new());
                errors.append(&mut walker.errors);
            }
            let mut named = Vec::new();
            for t in args.types.iter() {
                lifetimes_in(t, &mut named);
            }
            if args.parenthesized {
                if !tracked && let Some(l) = named.iter().find(|l| !l.is_anonymous()) {
                    errors.push((
                        l.range,
                        "named lifetimes in `Fn` bounds are not supported yet".to_owned(),
                    ));
                }
                // An elided lifetime in what it returns is the one its
                // parameters elide, as a function's (E0106 if they elide
                // none or several).
                let mut inputs = Vec::new();
                for t in args.types.iter() {
                    elided_in(t, &mut inputs);
                }
                for b in args.bindings.iter() {
                    let mut found = Vec::new();
                    elided_in(&b.ty, &mut found);
                    lifetimes_in(&b.ty, &mut named);
                    if !tracked
                        && named.iter().any(|l| {
                            !l.is_anonymous()
                                && b.ty_range.start() <= l.range.start()
                                && l.range.end() <= b.ty_range.end()
                        })
                    {
                        errors.push((
                            b.ty_range,
                            "named lifetimes in `Fn` bounds are not supported yet".to_owned(),
                        ));
                    } else if !tracked && !found.is_empty() && inputs.len() != 1 {
                        for at in found {
                            errors.push((at, "missing lifetime specifier".to_owned()));
                        }
                    }
                }
                continue;
            }
            let mut elided = Vec::new();
            for t in args.types.iter() {
                elided_in(t, &mut elided);
            }
            for b in args.bindings.iter() {
                elided_in(&b.ty, &mut elided);
                if !tracked {
                    lifetimes_in(&b.ty, &mut named);
                }
            }
            for at in elided {
                errors.push((
                    at,
                    "`&` without an explicit lifetime name cannot be used here".to_owned(),
                ));
            }
            if let Some(l) = named.iter().find(|l| !l.is_anonymous())
                && !in_core
                && !tracked
            {
                errors.push((
                    l.range,
                    "lifetimes in the generic arguments of bounds are not supported yet".to_owned(),
                ));
            }
        }
    }
}

/// A reference to a selected output must not infer the prerequisites of
/// that selection from the output itself. Check its stored rows against the
/// declaration's existing bounds, independently of captured input rows.
fn selected_pointees_wf(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    row: &[Region],
    bounds: &[Outlives<Region>],
) -> bool {
    if !ty.has_aliases() {
        return true;
    }
    let mut pending = vec![(ty, row)];
    while let Some((ty, row)) = pending.pop() {
        if let TyKind::Ref(_, inner) = ty.kind() {
            let Some((&lifetime, inner_row)) = row.split_first() else {
                return false;
            };
            if let TyKind::Alias(alias) = inner.kind()
                && has_projection_inputs(items, alias)
                && !has_declared_projection_inputs(alias)
            {
                let Some(output) = super::selected::projection(items, sigs, alias, inner_row)
                else {
                    return false;
                };
                let output_ty = flux_solve::traits::normalize(items, sigs, &[], inner);
                if stored_regions(items, output_ty, &output)
                    .into_iter()
                    .any(|r| !outlives_known(Outlives::Region(r, lifetime), bounds))
                    || outlives_type_components(items, sigs, output_ty)
                        .into_iter()
                        .any(|t| !outlives_known(Outlives::Type(t, lifetime), bounds))
                {
                    return false;
                }
            }
            pending.push((inner, inner_row));
            continue;
        }
        if matches!(
            ty.kind(),
            TyKind::Alias(_) | TyKind::Closure(..) | TyKind::FnPtr(_) | TyKind::FnDef(_)
        ) {
            continue;
        }
        let Some((_, children)) = split_row(items, ty, row) else {
            return false;
        };
        pending.extend(children);
    }
    true
}

/// The variances of the parameters of the structs from `from` on, given
/// those before: each the meet of its uses' in fields, until nothing
/// changes, as structs may contain each other.
fn struct_variances(items: &ItemTree, sigs: &mut Signatures, from: usize) {
    loop {
        let mut changed = false;
        for (id, s) in items.structs.iter().skip(from) {
            let lifetimes = s.generics.lifetimes.len();
            let mut acc = sigs.regions.structs[id].variances.to_vec();
            let fields = sigs.structs[id];
            for (&ty, regions) in fields.iter().zip(sigs.regions.structs[id].fields.iter()) {
                let mut walk = VarianceWalk {
                    items,
                    sigs,
                    regions,
                    next: 0,
                    lifetimes,
                    acc: &mut acc,
                };
                walk.go(ty, Variance::Covariant);
            }
            for (alias, regions) in &sigs.regions.structs[id].selected_inputs {
                let mut walk = VarianceWalk {
                    items,
                    sigs,
                    regions,
                    next: 0,
                    lifetimes,
                    acc: &mut acc,
                };
                for &input in alias.args {
                    walk.go(input, Variance::Invariant);
                }
            }
            if *acc != *sigs.regions.structs[id].variances {
                changed = true;
                let mut entry = sigs.regions.structs[id].clone();
                entry.variances = acc.into();
                sigs.regions.structs.insert(id, entry);
            }
        }
        if !changed {
            return;
        }
    }
}

/// The variances of a struct's parameters in one field's type.
struct VarianceWalk<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    regions: &'a [Region],
    next: usize,
    lifetimes: usize,
    acc: &'a mut [Variance],
}

impl VarianceWalk<'_> {
    fn slot(&mut self, v: Variance) {
        if let Some(Region::Param(i)) = self.regions.get(self.next)
            && let Some(a) = self.acc.get_mut(*i as usize)
        {
            *a = a.join(v);
        }
        self.next += 1;
    }

    fn go(&mut self, ty: Ty, ambient: Variance) {
        if let TyKind::Param(p) = ty.kind() {
            if let Some(a) = self.acc.get_mut(self.lifetimes + p.index as usize) {
                *a = a.join(ambient);
            }
            return;
        }
        let mut variances =
            PartVariances::of(self.items, self.sigs, ty).unwrap_or(PartVariances::INVARIANT);
        slot_parts(self.items, ty, |part| match part {
            SlotPart::Own(own) => {
                for _ in 0..own {
                    self.slot(ambient.xform(variances.next()));
                }
            }
            SlotPart::Type(ty) => self.go(ty, ambient.xform(variances.next())),
        });
    }
}

/// How a type varies with each part of its row of region slots, in order.
pub(crate) struct PartVariances<'a> {
    known: Cow<'a, [Variance]>,
    rest: Variance,
    next: usize,
}

impl<'a> PartVariances<'a> {
    const INVARIANT: PartVariances<'static> = PartVariances {
        known: Cow::Borrowed(&[]),
        rest: Variance::Invariant,
        next: 0,
    };

    /// `None` for a function pointer that does not say.
    pub(crate) fn of(items: &ItemTree, sigs: &'a Signatures, ty: Ty) -> Option<Self> {
        let behind = |m| match m {
            crate::Mutability::Not => Variance::Covariant,
            crate::Mutability::Mut => Variance::Invariant,
        };
        let (known, rest) = match ty.kind() {
            TyKind::Ref(m, _) => (Cow::Borrowed(&[Variance::Covariant][..]), behind(m)),
            TyKind::RawPtr(m, _) => (Cow::default(), behind(m)),
            TyKind::Adt(adt, _) => {
                let table = sigs.regions.structs.get(adt.strukt);
                let known = table.map_or(&[][..], |t| &t.variances);
                (Cow::Borrowed(known), Variance::Invariant)
            }
            // `dyn Tr + 'a` is covariant in `'a`.
            TyKind::Dynamic(_) => (
                Cow::Borrowed(&[Variance::Covariant][..]),
                Variance::Invariant,
            ),
            TyKind::FnPtr(sig) if sig.regions.is_some() => {
                let (free, types) = super::fn_pointer_variances(items, sigs, sig)?;
                (Cow::Owned([free, types].concat()), Variance::Invariant)
            }
            TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::FnDef(_) => {
                (Cow::default(), Variance::Invariant)
            }
            _ => (Cow::default(), Variance::Covariant),
        };
        Some(PartVariances {
            known,
            rest,
            next: 0,
        })
    }

    pub(crate) fn next(&mut self) -> Variance {
        let variance = self.known.get(self.next).copied().unwrap_or(self.rest);
        self.next += 1;
        variance
    }
}

/// rustc's default recursion limit.
const RECURSION_LIMIT: u32 = 128;

/// What the parameters of the structs from `from` on outlive: their
/// bounds, and what their fields' types imply, until nothing changes.
fn struct_outlives(items: &ItemTree, sigs: &mut Signatures, from: usize, errors: &mut Errors) {
    let mut explicit: Vec<Vec<Outlives<Region>>> = Vec::new();
    for (id, s) in items.structs.iter().skip(from) {
        let names: Vec<Option<Symbol>> =
            s.generics.lifetimes.iter().map(|l| Some(l.name)).collect();
        let type_names: Vec<Symbol> = s.generics.params.iter().map(|p| p.name).collect();
        let mut out = Vec::new();
        let mut list = Vec::new();
        let self_regions: Vec<_> = (0..s.generics.lifetimes.len() as u32)
            .map(Region::Param)
            .collect();
        bounds_outlives(
            items,
            sigs,
            s.loc.module,
            &s.generics,
            &names,
            TypeScope {
                generics: &type_names,
                self_ty: Some(Ty::adt(id, s.name, &crate::params_of(&s.generics, 0))),
                ..TypeScope::default()
            },
            Some(&self_regions),
            &mut out,
            None,
            &mut list,
        );
        dedup(&mut list);
        errors.extend(list.into_iter().map(|(r, m)| (s.loc.file, r, m)));
        if let Some(metadata) = sigs.regions.structs.get(id) {
            check_bound_wf(
                items,
                sigs,
                &s.generics,
                sigs.struct_predicates.get(id).map_or(&[][..], |p| p),
                None,
                &metadata.bound_selfs,
                &metadata.bound_traits,
                &mut out,
                &mut Vec::new(),
            );
        }
        explicit.push(out);
    }
    for ((id, _), explicit) in items.structs.iter().skip(from).zip(&explicit) {
        sigs.regions.structs.get_mut(id).unwrap().outlives = explicit.as_slice().into();
    }
    // Each round adds what one more level of nesting implies. A declaration
    // that recurs with ever larger arguments never settles, as in rustc.
    for round in 0.. {
        let mut changed = Vec::new();
        for (id, data) in items.structs.iter().skip(from) {
            let metadata = &sigs.regions.structs[id];
            let mut out = Vec::new();
            for (&ty, regions) in sigs.structs[id].iter().zip(metadata.fields.iter()) {
                inferred_outlives(items, sigs, ty, regions, &mut out);
            }
            for (alias, regions) in &metadata.selected_inputs {
                let mut at = 0;
                for &input in alias.args {
                    let count = slots(items, input);
                    inferred_outlives(items, sigs, input, &regions[at..at + count], &mut out);
                    at += count;
                }
            }
            out.retain(|p| match *p {
                Outlives::Region(a, b) => {
                    a != Region::Erased && b != Region::Erased && a != b && a != Region::Static
                }
                Outlives::Type(_, b) => b != Region::Erased,
            });
            // Requirements only accumulate: rows that other declarations
            // reorder must not look like progress.
            let known = metadata.outlives.len();
            out.splice(0..0, metadata.outlives.iter().copied());
            dedup(&mut out);
            if out.len() > known {
                changed.push(data);
                sigs.regions.structs.get_mut(id).unwrap().outlives = out.into();
            }
        }
        let Some(data) = changed.first() else { break };
        if round == RECURSION_LIMIT {
            errors.push((
                data.loc.file,
                data.def_range,
                format!(
                    "overflow computing implied lifetime bounds for `{}`",
                    data.name
                ),
            ));
            break;
        }
    }
    // Static formation requirements and bounds on a trait object's lifetime
    // are declaration obligations, the former from explicit bounds alone.
    // Ordinary reference outlives inference must not silently turn an invalid
    // `struct S<'a> { value: Box<dyn StaticTrait + 'a> }` into a bounded ADT.
    for (k, (id, data)) in items.structs.iter().skip(from).enumerate() {
        let metadata = &sigs.regions.structs[id];
        for ((field, &ty), row) in crate::all_fields(data)
            .zip(sigs.structs[id].iter())
            .zip(metadata.fields.iter())
        {
            if !selected_pointees_wf(items, sigs, ty, row, &metadata.outlives) {
                errors.push((
                    data.loc.file,
                    field.range,
                    "selected projection output lifetime bound is not satisfied".into(),
                ));
            }
            let mut required = Vec::new();
            implied_outlives_with_static(items, sigs, ty, row, Some(Region::Static), &mut required);
            if required.into_iter().any(|bound| match bound {
                Outlives::Region(_, Region::Static) => !outlives_known(bound, &explicit[k]),
                Outlives::Region(..) => !outlives_known(bound, &metadata.outlives),
                Outlives::Type(..) => false,
            }) {
                errors.push((
                    data.loc.file,
                    field.range,
                    "lifetime bound not satisfied".to_owned(),
                ));
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../flux-syntax/tests/support/scaling.rs"]
mod static_bound_scaling;

#[cfg(test)]
mod static_bound_tests {
    use super::*;

    #[test]
    fn static_self_propagation_preserves_extension_boundary() {
        let source = "trait P:'static{} trait C:P{} trait G:C{} fn main(){}";
        let (_, _, hir) = flux_hir::lower_text("static-traits.rs", source);
        let (mut sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let find = |name: &str| {
            hir.items
                .traits
                .iter()
                .find(|(_, data)| data.name.as_str() == name)
                .unwrap()
                .0
        };
        let child = find("C");
        let grandchild = find("G");
        sigs.regions.traits.get_mut(child).unwrap().outlives = Box::default();
        sigs.regions.traits.get_mut(grandchild).unwrap().outlives = Box::default();
        let mut from = hir.items.core;
        from.traits = grandchild.index() as u32;
        inherit_static_self(&hir.items, &mut sigs, from);
        assert!(sigs.regions.traits[child].outlives.is_empty());
        assert_eq!(
            sigs.regions.traits[grandchild].outlives.as_ref(),
            [Outlives::Type(
                flux_solve::traits::trait_self_predicate(&hir.items, grandchild).self_ty,
                Region::Static
            )]
        );
    }

    /// No trait in this chain declares a static bound. Searching every
    /// ancestor from every declaration must not make this common case cubic.
    #[test]
    fn static_self_trait_chain_scales() {
        static_bound_scaling::assert_scales(
            "static Self propagation through trait chains",
            128,
            |count| {
                let mut source = String::from("trait T0 {}\n");
                for index in 1..count {
                    source.push_str(&format!("trait T{index}: T{} {{}}\n", index - 1));
                }
                source.push_str("fn main() {}\n");
                let (_, _, hir) = flux_hir::lower_text("static-traits.rs", &source);
                assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
                let (sigs, errors) = crate::signatures(&hir.items);
                assert!(errors.is_empty(), "{errors:?}");
                (hir.items, std::cell::RefCell::new(sigs))
            },
            |(items, sigs)| {
                // Amortize timer noise without timing parsing/signature work.
                for _ in 0..512 {
                    inherit_static_self(items, &mut sigs.borrow_mut(), items.core);
                }
            },
        );
    }
}

#[cfg(test)]
mod callback_metadata_tests {
    use super::*;

    #[test]
    fn independent_callback_retains_static_type_obligations() {
        let source = "fn get<T:'static>(x:&T)->&T{x}fn main(){}";
        let (_, _, hir) = flux_hir::lower_text("static-metadata.rs", source);
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(errors.is_empty(), "{errors:?}");
        let id = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "get" && f.owner.is_none())
            .unwrap()
            .0;
        let mut row = sigs.regions.fns[id].clone();
        assert_eq!(row.callback_binder, CallbackBinder::Independent);
        row.outlives = Box::default();
        assert_eq!(
            callback_binder(&hir.items, &sigs, id, &row),
            CallbackBinder::Unclassified
        );
    }

    #[test]
    fn incomplete_predicate_classification_fails_closed() {
        let source = "trait Tr<T>{type Out;} impl<T> Tr<T> for (){type Out=T;} fn get<'a>(_:&'a i32) where ():Tr<&'a i32,Out=&'a i32>{} fn main(){}";
        let (_, _, hir) = flux_hir::lower_text("metadata.rs", source);
        let (sigs, errors) = crate::signatures(&hir.items);
        assert!(
            errors.iter().all(|d| d.message
                == "lifetimes in the generic arguments of bounds are not supported yet"),
            "{errors:?}"
        );
        let id = hir
            .items
            .functions
            .iter()
            .find(|(_, f)| f.name.as_str() == "get" && f.owner.is_none())
            .unwrap()
            .0;
        let original = &sigs.regions.fns[id];
        assert_eq!(original.callback_binder, CallbackBinder::SignatureBound);
        for corruption in 0..8 {
            let mut r = original.clone();
            match corruption {
                0 => r.bound_selfs = Box::default(),
                1 => r.bound_traits = Box::default(),
                2 => r.bound_traits[0].args = Box::default(),
                3 => r.bound_traits[0].args[0] = Box::default(),
                4 => r.bound_traits[0].args[0][0] = Region::Param(999),
                5 => r.projections = Box::default(),
                6 => r.projections[0] = Box::default(),
                _ => r.owner = 1,
            }
            assert_eq!(
                callback_binder(&hir.items, &sigs, id, &r),
                CallbackBinder::Unclassified,
                "{corruption}: {r:?}"
            );
        }
    }
}
