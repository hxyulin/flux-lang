//! Opaque runtime type identities. Keys are types, never diagnostic spellings.

use flux_hir::ItemTree;
use flux_ty_ir::regions::{Region, instantiate as instantiate_regions, slots, split_row};
use flux_ty_ir::{AliasTy, DynTy, FnPtrRegions, FnRegion, Signatures, Ty, TyKind};
use rustc_hash::FxHashMap;

/// Identity after substitution and normalization, with stable fingerprints
/// and full structural key checks for fingerprint collisions.
pub fn of(items: &ItemTree, sigs: &Signatures, ty: Ty) -> Result<u128, &'static str> {
    let key = canonical(items, sigs, ty, 0, &mut FxHashMap::default())?;
    sigs.type_ids.of(items, key)
}

fn canonical(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    depth: u32,
    memo: &mut FxHashMap<(Ty, u32), Ty>,
) -> Result<Ty, &'static str> {
    if depth > 128 {
        return Err("type identity recursion limit reached");
    }
    if let Some(&result) = memo.get(&(ty, depth)) {
        return Ok(result);
    }
    let input = ty;
    let ty = crate::traits::instance_ty(items, sigs, ty, &[]);
    match ty.kind() {
        TyKind::Error
        | TyKind::Infer(_)
        | TyKind::Param(_)
        | TyKind::Alias(_)
        | TyKind::Opaque(_) => {
            return Err("type identity requires a fully resolved type");
        }
        TyKind::FnPtr(mut sig) => {
            let mut types = Vec::new();
            for &ty in sig.inputs_output {
                types.push(canonical(items, sigs, ty, depth + 1, memo)?);
            }
            let mut rows = Vec::new();
            if let Some(recipe) = sig.regions {
                let own = vec![
                    FnRegion::Static;
                    recipe.free as usize
                        + recipe
                            .types
                            .iter()
                            .map(|&ty| crate::regions::slots(items, ty))
                            .sum::<usize>()
                ];
                let bound: Vec<_> = (0..recipe.bound).map(FnRegion::Bound).collect();
                let expanded = flux_ty_ir::fn_regions::instantiate_with(
                    items,
                    sig,
                    &own,
                    &bound,
                    FnRegion::Static,
                    |alias, inputs| project_fn_regions(items, sigs, alias, inputs),
                )
                .ok_or("function pointer identity has invalid region metadata")?;
                // Only observed bound slots matter. Declaration names and
                // unused binders do not contribute to Rust type identity.
                let mut names = FxHashMap::default();
                for row in expanded {
                    let row: Vec<_> = row
                        .into_iter()
                        .map(|region| match region {
                            FnRegion::Bound(index) => {
                                let next = names.len() as u32;
                                FnRegion::Bound(*names.entry(index).or_insert(next))
                            }
                            _ => FnRegion::Static,
                        })
                        .collect();
                    rows.push(row);
                }
                sig.regions = if rows.iter().all(|r| r.is_empty()) {
                    None
                } else {
                    Some(FnPtrRegions::intern(names.len() as u32, 0, &rows, &[]))
                };
            } else if sig
                .inputs_output
                .iter()
                .any(|&ty| crate::regions::slots(items, ty) != 0)
            {
                return Err("function pointer identity requires region metadata");
            }
            sig.inputs_output = Ty::list(&types);
            let result = Ty::new(TyKind::FnPtr(sig));
            memo.insert((input, depth), result);
            return Ok(result);
        }
        TyKind::Dynamic(d) => {
            let mut failure = None;
            let mapped = d.map(
                |child| match canonical(items, sigs, child, depth + 1, memo) {
                    Ok(child) => child,
                    Err(error) => {
                        failure = Some(error);
                        Ty::ERROR
                    }
                },
            );
            if let Some(error) = failure {
                return Err(error);
            }
            let result = Ty::new(TyKind::Dynamic(canonicalize_dyn_callable(items, mapped)));
            memo.insert((input, depth), result);
            return Ok(result);
        }
        _ => {}
    }
    let mut failure = None;
    let ty = ty.map_children(
        |child| match canonical(items, sigs, child, depth + 1, memo) {
            Ok(child) => child,
            Err(error) => {
                failure = Some(error);
                Ty::ERROR
            }
        },
    );
    if let Some(error) = failure {
        return Err(error);
    }
    memo.insert((input, depth), ty);
    Ok(ty)
}

/// Normalize a callable `DynTy`'s explicit `FnPtr` to `None` whenever it is
/// equivalent to the compact `dyn Fn(...) -> ...` representation so `TypeId`
/// does not depend on whether `callable` was materialized during substitution.
fn canonicalize_dyn_callable(items: &ItemTree, mut d: DynTy) -> DynTy {
    if crate::fn_trait_kind(items, d.trait_).is_none() {
        return d;
    }
    let Some(sig) = d.callable_signature() else {
        return d;
    };
    if sig.abi != flux_hir::Abi::Rust
        || sig.is_unsafe
        || sig.is_variadic
        || d.args != [Ty::tuple(sig.params())]
        || d.assoc_tys != [sig.ret()]
    {
        return d;
    }
    let compact = match sig.regions {
        None => true,
        Some(r) => {
            let mut next_bound = 0u32;
            r.free == 0
                && r.types.is_empty()
                && r.projections.is_empty()
                && r.inputs_output.last().is_some_and(|row| row.is_empty())
                && r.inputs_output[..r.inputs_output.len() - 1]
                    .iter()
                    .flat_map(|row| row.iter())
                    .all(|&term| {
                        let ok = term == FnRegion::Bound(next_bound);
                        next_bound += 1;
                        ok
                    })
                && next_bound == r.bound
        }
    };
    if compact {
        d.callable = None;
    }
    d
}

/// Resolve a concrete `FnProjection`'s output region row by selecting its impl
/// and instantiating the impl's associated type region table.
fn project_fn_regions(
    items: &ItemTree,
    sigs: &Signatures,
    alias: AliasTy,
    inputs: &[FnRegion],
) -> Option<Vec<FnRegion>> {
    let alias = alias.map_args(|a| crate::traits::instance_ty(items, sigs, a, &[]));
    let (imp, impl_args) =
        crate::traits::select_impl(items, sigs, crate::traits::alias_predicate(alias))?;
    let impl_regions = sigs.regions.impls.get(imp)?;
    let rhs_ty = crate::traits::impl_type(sigs, imp, alias.name)?;

    let mut at = 0usize;
    let owner_lts = inputs.get(at..at + alias.owner_lifetimes as usize)?;
    at += alias.owner_lifetimes as usize;
    let mut arg_rows = Vec::with_capacity(alias.args.len());
    for &arg in alias.args {
        let n = slots(items, arg);
        arg_rows.push(inputs.get(at..at + n)?);
        at += n;
    }
    let family_lts = inputs.get(at..at + alias.family_lifetimes as usize)?;
    at += alias.family_lifetimes as usize;
    let mut family_arg_rows = Vec::with_capacity(alias.family_args.len());
    for &arg in alias.family_args {
        let n = slots(items, arg);
        family_arg_rows.push(inputs.get(at..at + n)?);
        at += n;
    }
    if at != inputs.len() {
        return None;
    }

    let mut lt_binds = vec![None; impl_regions.names.len()];
    let mut ty_binds: Vec<Option<Vec<FnRegion>>> = vec![None; impl_args.len()];
    for (&pat, &actual) in impl_regions.trait_lifetimes.iter().zip(owner_lts) {
        bind_region(pat, actual, &mut lt_binds)?;
    }
    match_region_row(
        items,
        sigs.impls[imp],
        &impl_regions.self_ty,
        alias.args[0],
        arg_rows[0],
        &mut lt_binds,
        &mut ty_binds,
    )?;
    if let Some(trait_ref) = sigs.impl_traits.get(imp) {
        for ((&pat_ty, pat_row), (&actual_ty, actual_row)) in trait_ref
            .args
            .iter()
            .zip(impl_regions.trait_args.iter())
            .zip(alias.args[1..].iter().zip(&arg_rows[1..]))
        {
            match_region_row(
                items,
                pat_ty,
                pat_row,
                actual_ty,
                actual_row,
                &mut lt_binds,
                &mut ty_binds,
            )?;
        }
    }

    let (own_row, all_lts, all_tys) =
        if let Some((_, family)) = impl_regions.families.iter().find(|(n, _)| *n == alias.name) {
            let mut lts = lt_binds;
            if lts.len() < family.owner as usize {
                lts.resize(family.owner as usize, None);
            }
            lts.truncate(family.owner as usize);
            lts.extend(family_lts.iter().copied().map(Some));
            let mut tys = ty_binds;
            tys.extend(family_arg_rows.iter().map(|r| Some(r.to_vec())));
            (&*family.value, lts, tys)
        } else if let Some((_, row)) = impl_regions.types.iter().find(|(n, _)| *n == alias.name) {
            (&**row, lt_binds, ty_binds)
        } else {
            return None;
        };

    let mut out = Vec::new();
    let mut ok = true;
    instantiate_regions(
        items,
        rhs_ty,
        own_row,
        &mut |r| match r {
            Region::Static => FnRegion::Static,
            Region::Param(i) => match all_lts.get(i as usize).copied().flatten() {
                Some(bound) => bound,
                None => {
                    ok = false;
                    FnRegion::Static
                }
            },
            Region::Erased | Region::Late(_) => {
                ok = false;
                FnRegion::Static
            }
        },
        &|i| {
            all_tys
                .get(i as usize)
                .and_then(|v| v.clone())
                .unwrap_or_default()
        },
        &mut out,
    );
    if !ok {
        return None;
    }
    let normalized = crate::traits::instance_ty(items, sigs, Ty::alias(alias), &[]);
    (out.len() == slots(items, normalized)).then_some(out)
}

fn bind_region(pat: Region, actual: FnRegion, binds: &mut [Option<FnRegion>]) -> Option<()> {
    match pat {
        Region::Param(i) => {
            let slot = binds.get_mut(i as usize)?;
            match *slot {
                Some(prev) if prev != actual => None,
                _ => {
                    *slot = Some(actual);
                    Some(())
                }
            }
        }
        Region::Static => (actual == FnRegion::Static).then_some(()),
        Region::Erased | Region::Late(_) => Some(()),
    }
}

fn match_region_row(
    items: &ItemTree,
    pat_ty: Ty,
    pat_row: &[Region],
    actual_ty: Ty,
    actual_row: &[FnRegion],
    lt_binds: &mut [Option<FnRegion>],
    ty_binds: &mut [Option<Vec<FnRegion>>],
) -> Option<()> {
    if let TyKind::Param(p) = pat_ty.kind() {
        let slot = ty_binds.get_mut(p.index as usize)?;
        match slot {
            Some(prev) if prev.as_slice() != actual_row => return None,
            _ => *slot = Some(actual_row.to_vec()),
        }
        return Some(());
    }
    let (pat_own, pat_children) = split_row(items, pat_ty, pat_row)?;
    let (actual_own, actual_children) = split_row(items, actual_ty, actual_row)?;
    if pat_own.len() != actual_own.len() || pat_children.len() != actual_children.len() {
        return None;
    }
    for (p, a) in pat_own.into_iter().zip(actual_own) {
        bind_region(p, a, lt_binds)?;
    }
    for ((p_ty, p_row), (a_ty, a_row)) in pat_children.into_iter().zip(actual_children) {
        match_region_row(items, p_ty, p_row, a_ty, a_row, lt_binds, ty_binds)?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_tuple_dag_canonicalization_visits_distinct_type_depth_pairs() {
        let mut ty = Ty::BOOL;
        for _ in 0..40 {
            ty = Ty::tuple(&[ty, ty]);
        }
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let mut memo = FxHashMap::default();
        assert_eq!(canonical(&items, &sigs, ty, 0, &mut memo).unwrap(), ty);
        assert_eq!(
            memo.len(),
            41,
            "canonicalization should cache each DAG node"
        );
        assert_eq!(
            of(&items, &sigs, ty).unwrap(),
            flux_ty_ir::type_identity::stable_id(&items, &[], ty).unwrap()
        );
    }
    #[test]
    fn memoized_shallow_subtree_does_not_skip_deeper_recursion_limit() {
        let shared = Ty::raw_ptr(crate::Mutability::Not, Ty::BOOL);
        let mut deep = shared;
        for _ in 0..127 {
            deep = Ty::raw_ptr(crate::Mutability::Not, deep);
        }
        let root = Ty::tuple(&[shared, deep]);
        let mut memo = FxHashMap::default();
        assert_eq!(
            canonical(
                &ItemTree::default(),
                &Signatures::default(),
                root,
                0,
                &mut memo
            ),
            Err("type identity recursion limit reached")
        );
        assert!(
            memo.contains_key(&(shared, 1)),
            "shallow occurrence must succeed before deep occurrence"
        );
        assert!(
            !memo.contains_key(&(shared, 128)),
            "failed deep occurrence must not be cached"
        );
    }

    #[test]
    fn dyn_callable_canonicalizes_empty_and_compact_forms() {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add(
            "dyn_tid.rs",
            r#"
            #[lang = "fn_once"] trait FnOnce<Args> { type Output; }
            #[lang = "fn"] trait Fn<Args>: FnOnce<Args> {}
            "#,
        );
        let items = ItemTree::new(&mut db, root, flux_intern::Symbol::intern("dyn_tid"), true);
        let fn_trait = items.lang_traits[&flux_intern::Symbol::intern("fn")];
        let fn_once = items.lang_traits[&flux_intern::Symbol::intern("fn_once")];
        let sigs = Signatures::default();
        let u8_ty = Ty::int(flux_ty_ir::IntTy::U8);
        let compact = Ty::new(TyKind::Dynamic(DynTy {
            callable: None,
            quantified: None,
            auto_traits: &[],
            trait_: fn_trait,
            name: flux_intern::Symbol::intern("Fn"),
            args: Ty::list(&[Ty::tuple(&[u8_ty])]),
            assoc_traits: flux_ty_ir::trait_id_list(&[fn_once]),
            assoc_names: flux_ty_ir::symbol_list(&[flux_intern::Symbol::intern("Output")]),
            assoc_tys: Ty::list(&[Ty::UNIT]),
        }));
        let explicit = Ty::new(TyKind::Dynamic(DynTy {
            callable: Some(Ty::new(TyKind::FnPtr(flux_ty_ir::FnSigTy {
                regions: Some(FnPtrRegions::intern(0, 0, &[vec![], vec![]], &[])),
                ..flux_ty_ir::FnSigTy::new(&[u8_ty], Ty::UNIT, false)
            }))),
            quantified: None,
            auto_traits: &[],
            trait_: fn_trait,
            name: flux_intern::Symbol::intern("Fn"),
            args: Ty::list(&[Ty::tuple(&[u8_ty])]),
            assoc_traits: flux_ty_ir::trait_id_list(&[fn_once]),
            assoc_names: flux_ty_ir::symbol_list(&[flux_intern::Symbol::intern("Output")]),
            assoc_tys: Ty::list(&[Ty::UNIT]),
        }));
        assert_eq!(
            of(&items, &sigs, compact).unwrap(),
            of(&items, &sigs, explicit).unwrap()
        );
    }

    #[test]
    fn fn_ptr_with_region_projection_canonicalizes_to_normalized_signature() {
        let mut db = flux_hir::SourceDb::new();
        let root = db.add(
            "fn_proj_tid.rs",
            r#"
            trait Family<'a> { type Output; }
            struct S;
            impl<'a> Family<'a> for S { type Output = &'a u8; }
            "#,
        );
        let items = ItemTree::new(
            &mut db,
            root,
            flux_intern::Symbol::intern("fn_proj_tid"),
            false,
        );
        let family = items.traits.iter().next().unwrap().0;
        let s_id = items.structs.iter().next().unwrap().0;
        let imp = items.impls.iter().next().unwrap().0;
        let s_ty = Ty::adt(s_id, flux_intern::Symbol::intern("S"), &[]);
        let ref_u8 = Ty::new(TyKind::Ref(
            crate::Mutability::Not,
            Ty::int(flux_ty_ir::IntTy::U8),
        ));
        let ref_s = Ty::new(TyKind::Ref(crate::Mutability::Not, s_ty));
        let family_ref = flux_ty_ir::TraitRef {
            trait_: family,
            name: flux_intern::Symbol::intern("Family"),
            args: &[],
        };
        let mut sigs = Signatures::default();
        sigs.impls.insert(imp, s_ty);
        sigs.impl_traits.insert(imp, family_ref);
        sigs.impl_types.insert(
            imp,
            Box::new([(flux_intern::Symbol::intern("Output"), ref_u8)]),
        );
        sigs.regions.impls.insert(
            imp,
            flux_ty_ir::regions::ImplRegions {
                names: Box::new([flux_ty_ir::regions::LifetimeName {
                    name: Some(flux_intern::Symbol::intern("'a")),
                    range: Default::default(),
                }]),
                trait_lifetimes: Box::new([Region::Param(0)]),
                types: Box::new([(
                    flux_intern::Symbol::intern("Output"),
                    Box::new([Region::Param(0)]),
                )]),
                ..Default::default()
            },
        );
        sigs.impl_index = flux_ty_ir::impl_index::ImplIndex::new(&items, &sigs);

        let alias = crate::traits::alias_of(
            &items,
            family_ref,
            s_ty,
            flux_intern::Symbol::intern("Output"),
        );
        let projected_fn = Ty::new(TyKind::FnPtr(flux_ty_ir::FnSigTy {
            regions: Some(FnPtrRegions::intern_with_projections(
                1,
                0,
                &[vec![FnRegion::Bound(0)], vec![FnRegion::Projection(0)]],
                &[],
                &[(alias, vec![FnRegion::Bound(0)])],
            )),
            ..flux_ty_ir::FnSigTy::new(&[ref_s], Ty::alias(alias), false)
        }));
        let direct_fn = Ty::new(TyKind::FnPtr(flux_ty_ir::FnSigTy {
            regions: Some(FnPtrRegions::intern(
                1,
                0,
                &[vec![FnRegion::Bound(0)], vec![FnRegion::Bound(0)]],
                &[],
            )),
            ..flux_ty_ir::FnSigTy::new(&[ref_s], ref_u8, false)
        }));
        assert_eq!(
            of(&items, &sigs, projected_fn).unwrap(),
            of(&items, &sigs, direct_fn).unwrap()
        );
    }
}
