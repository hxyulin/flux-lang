//! Well-formedness, supertrait cycles, and trivial-bounds checks.

use super::check_impl::extend_impl_associated_equalities;
use super::coherence::{broken_alias, collect_aliases};
use super::*;

/// Reports traits that are their own supertraits, through any others,
/// once per cycle, at the first trait's bound that leads into it. Only
/// cycles through the traits from `from` on are looked for: the traits
/// before cannot name them.
pub fn check_supertrait_cycles(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    from: ItemCounts,
) -> bool {
    let mut in_cycle: Vec<TraitId> = Vec::new();
    let mut found_any = false;
    for (start, data) in items.traits.iter().skip(from.traits as usize) {
        if in_cycle.contains(&start) {
            continue;
        }
        let Some(signature) = sigs.traits.get(start) else {
            continue;
        };
        for (i, (sup, is_projected)) in supertrait_edges(signature).enumerate() {
            // A path from `sup` back to `start`.
            let mut path = vec![sup];
            let mut seen = vec![sup];
            let Some(via_projection) = reaches(sigs, sup, start, &mut seen, &mut path) else {
                continue;
            };
            in_cycle.extend(path);
            in_cycle.push(start);
            // `Sup` in `trait Tr: Sup`, or in its `where Self: Sup`.
            let in_where = data.generics.predicates.iter().filter(|p| {
                matches!(&p.ty, flux_hir::TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper))
            });
            let range =
                data.supertraits
                    .iter()
                    .map(|b| b.range)
                    .chain(in_where.map(|p| p.bound.range))
                    .chain(data.generics.predicates.iter().filter_map(|p| {
                        p.ty.is_associated_bound_on_self().then_some(p.bound.range)
                    }))
                    .nth(i)
                    .unwrap_or(data.name_range);
            let clauses = if is_projected || via_projection {
                "implied"
            } else {
                "super"
            };
            found_any = true;
            diagnostics.push(Diagnostic {
                file: data.loc.file,
                range,
                message: format!(
                    "cycle detected when computing the {clauses} clauses of `{}`",
                    data.name
                ),
            });
            break;
        }
    }
    found_any
}

fn reaches(
    sigs: &Signatures,
    from: TraitId,
    to: TraitId,
    seen: &mut Vec<TraitId>,
    path: &mut Vec<TraitId>,
) -> Option<bool> {
    if from == to {
        return Some(false);
    }
    let signature = sigs.traits.get(from)?;
    for (sup, is_projected) in supertrait_edges(signature) {
        if seen.contains(&sup) && sup != to {
            continue;
        }
        seen.push(sup);
        path.push(sup);
        if let Some(via_projection) = reaches(sigs, sup, to, seen, path) {
            return Some(is_projected || via_projection);
        }
        path.pop();
    }
    None
}

fn supertrait_edges(signature: &TraitSig) -> impl Iterator<Item = (TraitId, bool)> + '_ {
    signature
        .supertraits
        .iter()
        .map(|sup| (sup.trait_, false))
        .chain(
            signature
                .projected_supertraits
                .iter()
                .map(|sup| (sup.trait_ref.trait_, true)),
        )
}

/// Reports bounds on types without generic parameters that do not hold,
/// such as `where S: Tr` for an `S` that does not implement `Tr`, or
/// `where S: Tr<Out = u8>` for one whose `Out` is another type, on the
/// items from `from` on.
pub fn check_trivial_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    from: ItemCounts,
) {
    let mut check = |written: &[&flux_hir::WherePredicate],
                     predicates: &[Predicate],
                     projections: Option<&[Projection]>,
                     file| {
        // Predicates follow the written bounds, less those that did not
        // resolve, without which they cannot be matched.
        if written.len() != predicates.len() {
            return;
        }
        for (written, &p) in written.iter().zip(predicates) {
            // A higher-ranked predicate is checked when the bound is needed,
            // even when its written binder has no uses in the predicate.
            if !written.bound.bound_lifetimes.is_empty()
                || p.self_ty.has_params()
                || p.trait_ref.args.iter().any(|a| a.has_params())
            {
                continue;
            }
            // A named lifetime other than `'static` is a generic parameter
            // too, as rustc has it, even though types erase it:
            // `where (PhantomData<&'a ()>, PhantomPinned): Unpin` is not
            // checked where it is written.
            let mut found = Vec::new();
            crate::regions::lifetimes_in(&written.ty, &mut found);
            crate::regions::lifetimes_in(&TypeRef::Path(written.bound.path.clone()), &mut found);
            if found.iter().any(|l| !l.is_static() && !l.is_anonymous()) {
                continue;
            }
            let result = flux_solve::traits::evaluate(items, sigs, &[], p);
            let result = if result == Evaluation::Unproven {
                let normalized = normalize_predicate(items, sigs, p);
                if normalized == p {
                    result
                } else {
                    flux_solve::traits::evaluate(items, sigs, &[], normalized)
                }
            } else {
                result
            };
            let range = TextRange::new(written.ty_range.start(), written.bound.range.end());
            let mut report = |message| {
                diagnostics.push(Diagnostic {
                    file,
                    range,
                    message,
                });
            };
            match result {
                Evaluation::Proven => {}
                Evaluation::Unproven => {
                    report(unmet(items, p));
                    continue;
                }
                Evaluation::Overflow => {
                    report(overflow_message(p));
                    continue;
                }
            }
            let bindings = written.bound.path.args.last().into_iter().flatten();
            for binding in bindings.flat_map(|args| args.bindings.iter()) {
                let Some(q) = projections.into_iter().flatten().find(|q| {
                    q.alias.name == binding.name
                        && alias_predicate(q.alias) == p
                        && !q.ty.has_params()
                }) else {
                    continue;
                };
                let found = normalize(items, sigs, &[], Ty::alias(q.alias));
                let expected = normalize(items, sigs, &[], q.ty);
                if !crate::overlap(found, expected) {
                    let alias = Ty::alias(q.alias);
                    report(format!("type mismatch resolving `{alias} == {expected}`"));
                }
            }
        }
    };
    fn written(generics: &Generics) -> Vec<&flux_hir::WherePredicate> {
        generics.predicates.iter().collect()
    }
    for (id, f) in items.functions.iter().skip(from.functions as usize) {
        let predicates = sigs.fn_predicates.get(id).map_or(&[][..], |p| p);
        let projections = sigs.fn_projections.get(id).map(|p| &p[..]);
        check(&written(&f.generics), predicates, projections, f.loc.file);
    }
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let predicates = sigs.impl_predicates.get(id).map_or(&[][..], |p| p);
        let projections = sigs.impl_projections.get(id).map(|p| &p[..]);
        check(&written(&imp.generics), predicates, projections, imp.file);
    }
    for (id, s) in items.structs.iter().skip(from.structs as usize) {
        let predicates = sigs.struct_predicates.get(id).map_or(&[][..], |p| p);
        let projections = sigs.struct_projections.get(id).map(|p| &p[..]);
        check(&written(&s.generics), predicates, projections, s.loc.file);
    }
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let predicates = sigs.trait_predicates.get(id).map_or(&[][..], |p| p);
        let projections = sigs.traits.get(id).map(|sig| &sig.header_projections[..]);
        // Those on `Self` are its supertraits.
        let mut written = written(&t.generics);
        written.retain(
            |p| !matches!(&p.ty, TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper)),
        );
        check(&written, predicates, projections, t.loc.file);
    }
}

/// Substituted declaration bounds on a trait's non-Self type parameters.
fn trait_argument_requirements<'a>(
    items: &'a ItemTree,
    sigs: &'a Signatures,
    predicate: Predicate,
) -> impl Iterator<Item = Predicate> + 'a {
    let args: Vec<_> = std::iter::once(predicate.self_ty)
        .chain(predicate.trait_ref.args.iter().copied())
        .collect();
    let declared = sigs
        .trait_predicates
        .get(predicate.trait_ref.trait_)
        .map_or(&[][..], |p| p.as_ref());
    let projected = sigs
        .traits
        .get(predicate.trait_ref.trait_)
        .map_or(&[][..], |sig| sig.projected_supertraits.as_ref());
    let explicit = declared
        .iter()
        .filter(move |p| !projected.contains(p))
        .map(move |p| p.subst(&args));
    let implicit = items.traits[predicate.trait_ref.trait_]
        .generics
        .params
        .iter()
        .zip(predicate.trait_ref.args)
        .filter(|(p, _)| !p.is_const() && !p.maybe_unsized)
        .filter_map(move |(_, &ty)| {
            sigs.builtins.sized.map(|id| {
                TraitRef {
                    trait_: id,
                    name: items.traits[id].name,
                    args: &[],
                }
                .with_self(ty)
            })
        });
    explicit.chain(implicit)
}

/// Owner equalities exclude contracts quantified by a family's own binders.
fn trait_owner_projections(sigs: &Signatures, id: TraitId) -> Vec<Projection> {
    let declared = sigs.trait_projections.get(id).map_or(&[][..], |p| p);
    let Some(signature) = sigs.traits.get(id) else {
        return declared.to_vec();
    };
    declared
        .iter()
        .enumerate()
        .filter_map(|(index, &projection)| {
            if index < signature.header_projections.len() {
                return Some(projection);
            }
            let TyKind::Alias(family) = projection.alias.self_ty().kind() else {
                return Some(projection);
            };
            if family.trait_ != id {
                return Some(projection);
            }
            let local = signature
                .families
                .iter()
                .find(|(name, _)| *name == family.name)
                .map(|(_, family)| family);
            local
                .is_none_or(|family| {
                    family.lifetimes == 0
                        && family.params.is_empty()
                        && family.predicates.is_empty()
                        && family.projections.is_empty()
                })
                .then_some(projection)
        })
        .collect()
}

/// Checks that the types in items' signatures meet the bounds of the
/// structs they name, given the bounds in scope where they are written:
/// `W<u8>` with `struct W<T: Tr>` needs `u8: Tr` (E0277). As in rustc, a
/// struct's bounds are not assumed where it is named, so `fn f<T>(w:
/// W<T>)` needs `T: Tr` too, and an associated type needs its trait:
/// `<T as Tr>::Out` needs `T: Tr`. The types in bounds are checked too.
/// Each unmet bound is reported once per item, at the innermost type
/// that needs it where it is first met, as rustc does.
pub fn check_well_formed(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let scope = |predicates: Vec<Predicate>, mut projections: Vec<Projection>| {
        let env = elaborate(sigs, &predicates);
        projections.extend(implied_projections(sigs, &env));
        (env, projections)
    };
    // Nominal and trait argument bounds both create declaration obligations.
    // Without either, only associated types require well-formedness checks.
    let struct_bounds = sigs.struct_predicates.iter().next().is_some()
        || sigs.struct_projections.iter().next().is_some();
    let declaration_bounds =
        struct_bounds || sigs.trait_predicates.iter().any(|(_, p)| !p.is_empty());
    let aliased = |tys: &[Ty]| tys.iter().any(|t| t.has_aliases());
    let aliased_bounds = |predicates: &[Predicate], declared: &[Projection]| {
        predicates
            .iter()
            .any(|p| p.self_ty.has_aliases() || aliased(p.trait_ref.args))
            || declared
                .iter()
                .any(|q| q.ty.has_aliases() || aliased(q.alias.args))
    };
    let aliased_owner = |owner: Option<Owner>| {
        let (predicates, declared) = match owner {
            Some(Owner::Impl(imp)) => (
                sigs.impl_predicates.get(imp),
                sigs.impl_projections.get(imp),
            ),
            Some(Owner::Trait(t)) => (sigs.trait_predicates.get(t), sigs.trait_projections.get(t)),
            None => return false,
        };
        aliased_bounds(
            predicates.map_or(&[][..], |p| p),
            declared.map_or(&[][..], |p| p),
        )
    };
    for (id, s) in items.structs.iter().skip(from.structs as usize) {
        let own = sigs.struct_predicates.get(id).map_or(&[][..], |p| p);
        let declared = sigs.struct_projections.get(id).map_or(&[][..], |p| p);
        check_caller_supertraits(
            items,
            sigs,
            (own, &flux_solve::unsized_params(items, None, &s.generics)),
            declared.to_vec(),
            s.loc.file,
            s.def_range,
            diagnostics,
        );
        if !declaration_bounds && !aliased(sigs.structs[id]) && !aliased_bounds(own, declared) {
            continue;
        }
        let (env, projections) = scope(own.to_vec(), declared.to_vec());
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(items, None, &s.generics),
            env: &env,
            projections: &projections,
            aliases: true,
        };
        let span = TextRange::new(
            s.def_range.start(),
            s.def_range.end().max(s.generics.range.end()),
        );
        let mut check = WfCheck::new(items, sigs, s.loc.file, &wf, span, diagnostics);
        for (field, &ty) in crate::all_fields(s).zip(sigs.structs[id]) {
            check.ty(ty, Some(&field.ty), WfRange::at(field.range));
        }
        check.bounds(&s.generics, own, declared);
    }
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let own = sigs.impl_predicates.get(id).map_or(&[][..], |p| p);
        let declared = sigs.impl_projections.get(id).map_or(&[][..], |p| p);
        check_caller_supertraits(
            items,
            sigs,
            (
                own,
                &flux_solve::unsized_params(items, Some(Owner::Impl(id)), &Generics::default()),
            ),
            declared.to_vec(),
            imp.file,
            imp.def_range,
            diagnostics,
        );
        let types = sigs.impl_types.get(id).map_or(&[][..], |t| t);
        let trait_args = sigs.impl_traits.get(id).map_or(&[][..], |t| t.args);
        if !declaration_bounds
            && !sigs.impls[id].has_aliases()
            && !aliased(trait_args)
            && !types.iter().any(|&(_, t)| t.has_aliases())
            && !aliased_bounds(own, declared)
        {
            continue;
        }
        // rustc checks no more of a block with a parameter its header does
        // not constrain (E0207).
        let constrained = (0..imp.generics.params.len() as u32).all(|i| {
            crate::constrains_param(sigs.impls[id], i)
                || trait_args.iter().any(|&a| crate::constrains_param(a, i))
        });
        if !constrained {
            continue;
        }
        let (env, projections) = scope(own.to_vec(), declared.to_vec());
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(
                items,
                Some(Owner::Impl(id)),
                &Generics::default(),
            ),
            env: &env,
            projections: &projections,
            aliases: true,
        };
        let mut check = WfCheck::new(items, sigs, imp.file, &wf, imp.def_range, diagnostics);
        // rustc reports the bounds of structs in a header's types at the
        // whole type, and associated types where they are.
        let whole = |range| WfRange {
            whole: Some(range),
            ..WfRange::at(range)
        };
        check.ty(sigs.impls[id], Some(&imp.self_ty), whole(imp.self_range));
        if let (Some(t), Some(bound)) = (sigs.impl_traits.get(id), &imp.trait_ref) {
            check.trait_arguments(t.with_self(sigs.impls[id]), bound.range);
            let written = bound.path.args.last().and_then(Option::as_ref);
            for (i, &arg) in t.args.iter().enumerate() {
                let part = written.and_then(|a| Some((a.types.get(i)?, a.ranges[i])));
                let at = WfRange {
                    whole: Some(bound.range),
                    ..WfRange::at(part.map_or(bound.range, |(_, r)| r))
                };
                check.ty(arg, part.map(|(t, _)| t), at);
            }
        }
        check.bounds(&imp.generics, own, declared);
        for (written, &(_, ty)) in imp.types.iter().zip(types) {
            let family = sigs
                .impl_families
                .get(id)
                .and_then(|families| families.iter().find(|(name, _)| *name == written.name))
                .map(|(_, family)| family);
            let mut predicates = own.to_vec();
            let mut equalities = declared.to_vec();
            if let Some(family) = family {
                predicates.extend(family.predicates.iter().copied());
                equalities.extend(family.projections.iter().copied());
            }
            let (env, projections) = scope(predicates, equalities);
            let wf = WfScope {
                unsized_params: flux_solve::unsized_params(
                    items,
                    Some(Owner::Impl(id)),
                    &written.generics,
                ),
                env: &env,
                projections: &projections,
                aliases: true,
            };
            let mut check =
                WfCheck::new(items, sigs, imp.file, &wf, written.item_range, diagnostics);
            check.ty(ty, Some(&written.ty), WfRange::at(written.ty_range));
            if let Some(family) = family {
                check.bounds(&written.generics, &family.predicates, &family.projections);
            }
        }
    }
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let own = sigs.trait_predicates.get(id).map_or(&[][..], |p| p);
        let all_declared = sigs.trait_projections.get(id).map_or(&[][..], |p| p);
        let declared = trait_owner_projections(sigs, id);
        let header = sigs
            .traits
            .get(id)
            .map_or(&[][..], |sig| &sig.header_projections);
        check_caller_supertraits(
            items,
            sigs,
            (
                &owner_predicates(items, sigs, Some(Owner::Trait(id))),
                &flux_solve::unsized_params(items, Some(Owner::Trait(id)), &Generics::default()),
            ),
            header.to_vec(),
            t.loc.file,
            t.def_range,
            diagnostics,
        );
        if !declaration_bounds && !aliased_bounds(own, &declared) && t.types.is_empty() {
            continue;
        }
        let (env, projections) = scope(
            owner_predicates(items, sigs, Some(Owner::Trait(id))),
            Vec::new(),
        );
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(
                items,
                Some(Owner::Trait(id)),
                &Generics::default(),
            ),
            env: &env,
            projections: &projections,
            aliases: true,
        };
        let span = TextRange::new(
            t.def_range.start(),
            t.def_range.end().max(t.generics.range.end()),
        );
        let mut check = WfCheck::new(items, sigs, t.loc.file, &wf, span, diagnostics);
        check.bounds(&t.generics, own, &declared);
        if sigs.traits[id].defaults.iter().any(Option::is_some) {
            let mut predicate = trait_self_predicate(items, id);
            let mut args: Vec<_> = std::iter::once(predicate.self_ty)
                .chain(predicate.trait_ref.args.iter().copied())
                .collect();
            for (index, default) in sigs.traits[id].defaults.iter().enumerate() {
                if let Some(default) = default {
                    args[index + 1] = default.subst(&args);
                }
            }
            predicate.trait_ref.args = Ty::list(&args[1..]);
            check.trait_argument_defaults(predicate, span);
        }
        for bound in &sigs.traits[id].supertraits {
            check.trait_arguments(bound.with_self(Ty::param(0, kw::SelfUpper)), span);
        }
        for written in &t.types {
            let family = sigs
                .traits
                .get(id)
                .and_then(|signature| {
                    signature
                        .families
                        .iter()
                        .find(|(name, _)| *name == written.name)
                })
                .map(|(_, family)| family);
            let Some(family) = family else { continue };
            let mut predicates = owner_predicates(items, sigs, Some(Owner::Trait(id)));
            predicates.extend(family.predicates.iter().copied());
            let (env, mut projections) = scope(predicates, declared.clone());
            projections.extend(family.projections.iter().copied());
            let wf = WfScope {
                unsized_params: flux_solve::unsized_params(
                    items,
                    Some(Owner::Trait(id)),
                    &written.generics,
                ),
                env: &env,
                projections: &projections,
                aliases: true,
            };
            let mut check = WfCheck::new(
                items,
                sigs,
                t.loc.file,
                &wf,
                written.item_range,
                diagnostics,
            );
            check.bounds(&written.generics, &family.predicates, &family.projections);
            let mut alias = alias_of(
                items,
                trait_self_predicate(items, id).trait_ref,
                Ty::param(0, kw::SelfUpper),
                written.name,
            );
            alias.family_args = Ty::list(&crate::params_of(
                &written.generics,
                family.owner_params as usize,
            ));
            for (_, bound) in sigs.traits[id]
                .type_bounds
                .iter()
                .filter(|(name, _)| *name == written.name)
            {
                check.trait_arguments(bound.with_self(Ty::alias(alias)), written.item_range);
            }
            let output: Vec<_> = all_declared
                .iter()
                .filter(|projection| {
                    matches!(projection.alias.self_ty().kind(), TyKind::Alias(alias)
                    if alias.trait_ == id && alias.name == written.name)
                })
                .copied()
                .collect();
            check.bound_aliases(&[], &output);
        }
    }
    for (id, konst) in items.consts.iter().skip(from.consts as usize) {
        if !declaration_bounds && !sigs.consts[id].has_aliases() && !aliased_owner(konst.owner) {
            continue;
        }
        let (env, projections) = scope(
            owner_predicates(items, sigs, konst.owner),
            flux_solve::traits::owner_projections(items, sigs, konst.owner),
        );
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(items, konst.owner, &Generics::default()),
            env: &env,
            projections: &projections,
            aliases: true,
        };
        let mut check = WfCheck::new(
            items,
            sigs,
            konst.loc.file,
            &wf,
            konst.def_range,
            diagnostics,
        );
        check.ty(
            sigs.consts[id],
            Some(&konst.ty),
            WfRange::at(konst.ty_range),
        );
        check.owner_bounds(konst.owner);
    }
    for (id, f) in items.functions.iter().skip(from.functions as usize) {
        let sig = &sigs.fns[id];
        let own = sigs.fn_predicates.get(id).map_or(&[][..], |p| p);
        let declared = sigs.fn_projections.get(id).map_or(&[][..], |p| p);
        check_caller_supertraits(
            items,
            sigs,
            (
                &predicates_of(items, sigs, id),
                &flux_solve::unsized_params(items, f.owner, &f.generics),
            ),
            caller_projections_of(items, sigs, id),
            f.loc.file,
            f.sig_range,
            diagnostics,
        );
        if !declaration_bounds
            && !aliased(&sig.params)
            && !sig.ret.has_aliases()
            && !aliased_bounds(own, declared)
            && !aliased_owner(f.owner)
        {
            continue;
        }
        let env = elaborate(sigs, &predicates_of(items, sigs, id));
        let mut projections = projections_of(items, sigs, id);
        if let Some(Owner::Impl(imp)) = f.owner {
            extend_impl_associated_equalities(items, sigs, imp, &mut projections);
        }
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(items, f.owner, &f.generics),
            env: &env,
            projections: &projections,
            aliases: true,
        };
        let mut check = WfCheck::new(items, sigs, f.loc.file, &wf, f.sig_range, diagnostics);
        for (i, (param, &ty)) in f.params.iter().zip(&sig.params).enumerate() {
            // `self` in `&self`, as rustc points, but the whole of it for
            // what an associated type is.
            let range = if i == 0 && f.has_self {
                WfRange {
                    bound: TextRange::new(param.range.end() - 4, param.range.end()),
                    projection: param.range,
                    whole: None,
                }
            } else {
                WfRange::at(param.range)
            };
            check.ty(ty, Some(&param.ty), range);
        }
        check.ty(sig.ret, Some(&f.ret), WfRange::at(f.ret_range));
        check.owner_bounds(f.owner);
        check.bounds(&f.generics, own, declared);
        if f.has_body {
            let types = f.params.iter().map(|p| p.range).zip(sig.params.iter());
            check.normalized(types.chain([(f.ret_range, &sig.ret)]));
        }
        // A trait's method in an `impl` block: its trait's signature, for
        // the block's types, at the whole signature, given the method's
        // bounds in the trait as well.
        let Some(imp) = items.impl_of(id) else {
            continue;
        };
        let (Some(t), Some(&trait_ref)) = (items.impls[imp].trait_, sigs.impl_traits.get(imp))
        else {
            continue;
        };
        let Some(required) = items.traits[t].function(items, f.name) else {
            continue;
        };
        let mut args = vec![sigs.impls[imp]];
        args.extend_from_slice(trait_ref.args);
        let first_own = items.impls[imp].generics.len();
        args.extend(
            f.generics
                .params
                .iter()
                .enumerate()
                .map(|(j, p)| Ty::param((first_own + j) as u32, p.name)),
        );
        if args.len()
            != owner_param_count(items, Some(Owner::Trait(t)))
                + items.functions[required].generics.len()
        {
            continue;
        }
        let mut assumed = predicates_of(items, sigs, id);
        let theirs = sigs.fn_predicates.get(required).into_iter().flatten();
        assumed.extend(theirs.map(|p| p.subst(&args)));
        let env = elaborate(sigs, &assumed);
        let wf = WfScope {
            unsized_params: flux_solve::unsized_params(items, f.owner, &f.generics),
            env: &env,
            projections: &projections,
            aliases: false,
        };
        let required = sigs.fns[required].subst(&args);
        let mut check = WfCheck::new(items, sigs, f.loc.file, &wf, f.def_range, diagnostics);
        for &ty in required.params.iter().chain([&required.ret]) {
            check.ty(ty, None, WfRange::at(f.def_range));
        }
    }
}

/// The well-formedness checks of one item's signature, which report
/// each unmet bound once, as rustc does.
struct WfCheck<'a, 'd> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    file: FileId,
    scope: &'a WfScope<'a>,
    /// Where an associated type in the item's bounds whose trait does
    /// not hold is reported: the item's signature, or its name.
    span: TextRange,
    diagnostics: &'d mut Vec<Diagnostic>,
    /// The unmet bounds reported.
    reported: Vec<Predicate>,
}

impl<'a, 'd> WfCheck<'a, 'd> {
    fn new(
        items: &'a ItemTree,
        sigs: &'a Signatures,
        file: FileId,
        scope: &'a WfScope<'a>,
        span: TextRange,
        diagnostics: &'d mut Vec<Diagnostic>,
    ) -> WfCheck<'a, 'd> {
        WfCheck {
            items,
            sigs,
            file,
            scope,
            span,
            diagnostics,
            reported: Vec::new(),
        }
    }

    fn solver(&self) -> RigidSolver<'a> {
        RigidSolver::new(
            self.items,
            self.sigs,
            self.scope.env,
            self.scope.projections,
            &self.scope.unsized_params,
        )
    }

    fn report(&mut self, range: TextRange, message: String) {
        let d = Diagnostic {
            file: self.file,
            range,
            message,
        };
        if !self.diagnostics.contains(&d) {
            self.diagnostics.push(d);
        }
    }

    /// Reports how `ty`, written as `written`, fails the bounds of the
    /// structs and traits of associated types it names.
    fn ty(&mut self, ty: Ty, written: Option<&TypeRef>, range: WfRange) {
        let mut found = Vec::new();
        unmet_struct_bounds(
            self.items,
            self.sigs,
            self.scope,
            ty,
            written,
            range,
            &mut self.reported,
            &mut found,
        );
        for (range, message) in found {
            self.report(range, message);
        }
        if !ty.has_aliases() {
            return;
        }
        let mut work = vec![ty];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(ty) = work.pop() {
            if !seen.insert(ty) {
                continue;
            }
            if let TyKind::Alias(alias) = ty.kind() {
                self.trait_arguments(alias_predicate(alias), range.bound);
            }
            work.extend(ty.children());
        }
    }

    /// A bound on a trait's non-Self parameter is an obligation at each
    /// occurrence, not a fact supplied by the bound being checked.
    fn trait_arguments(&mut self, predicate: Predicate, range: TextRange) {
        self.check_trait_arguments(predicate, range, false);
    }

    fn trait_argument_defaults(&mut self, predicate: Predicate, range: TextRange) {
        self.check_trait_arguments(predicate, range, true);
    }

    fn check_trait_arguments(&mut self, predicate: Predicate, range: TextRange, defaults: bool) {
        if self
            .sigs
            .trait_predicates
            .get(predicate.trait_ref.trait_)
            .is_none_or(|p| p.is_empty())
            && self.items.traits[predicate.trait_ref.trait_]
                .generics
                .params
                .iter()
                .all(|p| p.is_const() || p.maybe_unsized)
        {
            return;
        }
        let proof = RigidSolver::new(
            self.items,
            self.sigs,
            self.scope.env,
            self.scope.projections,
            &self.scope.unsized_params,
        );
        let normalized = |predicate: Predicate| Predicate {
            self_ty: proof.normalize_ty(predicate.self_ty, None),
            trait_ref: TraitRef {
                args: crate::ty::map_list(predicate.trait_ref.args, |ty| {
                    proof.normalize_ty(ty, None)
                }),
                ..predicate.trait_ref
            },
        };
        let mut work = vec![(predicate, 0)];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some((predicate, depth)) = work.pop() {
            if !seen.insert(predicate) {
                continue;
            }
            if depth > 128 {
                self.report(
                    range,
                    "trait argument requirements exceed recursion limit".into(),
                );
                break;
            }
            for requirement in trait_argument_requirements(self.items, self.sigs, predicate) {
                let goal = normalized(requirement);
                // Generic defaults are conditional: Rust checks their bounds
                // when a use selects the default. Concrete invalid defaults
                // still fail at the declaration.
                if defaults
                    && (goal.self_ty.has_params()
                        || goal.trait_ref.args.iter().any(|t| t.has_params()))
                {
                    continue;
                }
                let raw = proof.evaluate(requirement);
                let result = if raw == Evaluation::Proven || requirement == goal {
                    raw
                } else {
                    proof.evaluate(goal)
                };
                if result != Evaluation::Proven && !self.reported.contains(&goal) {
                    self.reported.push(goal);
                    let message = if raw == Evaluation::Overflow || result == Evaluation::Overflow {
                        overflow_message(goal)
                    } else {
                        unmet(self.items, goal)
                    };
                    self.report(range, message);
                }
                work.push((goal, depth + 1));
            }
        }
    }

    /// [`Self::ty`] for the types in bounds, `generics` as written and
    /// `predicates` and `declared` as resolved: each at the bound, or
    /// the binding, that has it.
    fn bounds(&mut self, generics: &Generics, predicates: &[Predicate], declared: &[Projection]) {
        self.bound_aliases(predicates, declared);
        if predicates.len() != generics.predicates.len() {
            return;
        }
        for (written, p) in generics.predicates.iter().zip(predicates) {
            self.trait_arguments(*p, written.bound.range);
            let at = WfRange::at(written.bound.range);
            for ty in std::iter::once(p.self_ty).chain(p.trait_ref.args.iter().copied()) {
                self.ty(ty, None, at);
            }
            let bindings = written.bound.path.args.last().into_iter().flatten();
            for b in bindings.flat_map(|a| a.bindings.iter()) {
                let q = declared.iter().find(|q| {
                    q.alias.name == b.name
                        && q.alias.trait_ == p.trait_ref.trait_
                        && q.alias.args[0] == p.self_ty
                });
                if let Some(q) = q {
                    self.ty(q.ty, Some(&b.ty), WfRange::at(b.range()));
                }
            }
        }
    }

    /// The associated types in the bounds of `owner`, the `impl` block or
    /// trait of an associated item, which rustc reports at the item.
    fn owner_bounds(&mut self, owner: Option<Owner>) {
        if let Some(Owner::Trait(trait_)) = owner {
            let declared = trait_owner_projections(self.sigs, trait_);
            let predicates = self
                .sigs
                .trait_predicates
                .get(trait_)
                .map_or(&[][..], |p| p);
            self.bound_aliases(predicates, &declared);
            return;
        }
        let (predicates, declared) = match owner {
            Some(Owner::Impl(imp)) => (
                self.sigs.impl_predicates.get(imp),
                self.sigs.impl_projections.get(imp),
            ),
            _ => return,
        };
        self.bound_aliases(
            predicates.map_or(&[][..], |p| p),
            declared.map_or(&[][..], |p| p),
        );
    }

    /// Reports the associated types in `predicates` and `declared` whose
    /// traits do not hold, at the item: rustc normalizes an item's bounds
    /// there.
    fn bound_aliases(&mut self, predicates: &[Predicate], declared: &[Projection]) {
        for projection in declared.iter().filter(|p| !p.alias.family_args.is_empty()) {
            let scope = WfScope {
                unsized_params: self.scope.unsized_params.clone(),
                env: self.scope.env,
                projections: self.scope.projections,
                aliases: true,
            };
            let mut found = Vec::new();
            unmet_struct_bounds(
                self.items,
                self.sigs,
                &scope,
                Ty::alias(projection.alias),
                None,
                WfRange::at(self.span),
                &mut self.reported,
                &mut found,
            );
            for (range, message) in found {
                self.report(range, message);
            }
        }
        if !self.scope.aliases {
            return;
        }
        let mut aliases = Vec::new();
        for p in predicates {
            collect_aliases(p.self_ty, &mut aliases);
            for &a in p.trait_ref.args {
                collect_aliases(a, &mut aliases);
            }
        }
        for q in declared {
            for &a in q.alias.args.iter().chain(q.alias.family_args) {
                collect_aliases(a, &mut aliases);
            }
            collect_aliases(q.ty, &mut aliases);
        }
        let proof = self.solver().original_memberships_only();
        for alias in aliases {
            let goal = proof.normalize_goal(alias_predicate(alias));
            if let Some((leaf, message)) =
                scoped_failure(self.items, self.sigs, &proof, goal, || {
                    flux_solve::traits::evaluate_declaration_input(
                        self.items,
                        self.sigs,
                        self.scope.env,
                        &self.scope.unsized_params,
                        goal,
                    )
                })
                && !self.reported.contains(&leaf)
            {
                self.reported.push(leaf);
                self.report(self.span, message);
            }
        }
    }

    /// What type checking a function's body adds, which normalizes the
    /// types of its signature, `types` with where each is written: an
    /// associated type whose trait does not hold, at the whole type, each
    /// associated type once, unless that is where its check reported it.
    fn normalized<'t>(&mut self, types: impl Iterator<Item = (TextRange, &'t Ty)>) {
        if !self.scope.aliases {
            return;
        }
        let mut seen = Vec::new();
        let proof = self.solver();
        for (range, &ty) in types {
            let mut aliases = Vec::new();
            collect_aliases(ty, &mut aliases);
            for alias in aliases {
                if seen.contains(&alias) {
                    continue;
                }
                seen.push(alias);
                let goal = proof.normalize_goal(alias_predicate(alias));
                if let Some((_, message)) =
                    scoped_failure(self.items, self.sigs, &proof, goal, || {
                        flux_solve::traits::evaluate_in(
                            self.items,
                            self.sigs,
                            self.scope.env,
                            &self.scope.unsized_params,
                            goal,
                        )
                    })
                {
                    self.report(range, message);
                }
            }
        }
    }
}

/// What a well-formedness check may assume: the elaborated bounds in
/// scope, and what they say associated types are.
pub struct WfScope<'a> {
    /// Which declaration parameters may be unsized, in generic argument order.
    pub unsized_params: Vec<bool>,
    pub env: &'a [Predicate],
    pub projections: &'a [Projection],
    /// Whether associated types need their traits: not where a trait's
    /// signature is checked for an `impl` block's types.
    pub aliases: bool,
}

/// Where a type's unmet bounds are reported: E0277s at `bound`, E0271s
/// at `projection` (rustc's spans differ for `&self`).
#[derive(Clone, Copy)]
struct WfRange {
    bound: TextRange,
    projection: TextRange,
    /// Where the bounds of structs are reported instead, if not at the
    /// type itself: an `impl` block's header's whole type.
    whole: Option<TextRange>,
}

impl WfRange {
    fn at(range: TextRange) -> WfRange {
        WfRange {
            bound: range,
            projection: range,
            whole: None,
        }
    }

    /// The range of a type inside this one, written at `range`.
    fn inner(self, range: TextRange) -> WfRange {
        WfRange {
            whole: self.whole,
            ..WfRange::at(range)
        }
    }
}

/// The range of `ty` as written, if it is a path: from its first segment
/// (or qualified self) to its last segment or generic arguments.
fn written_range(ty: &TypeRef) -> Option<TextRange> {
    let TypeRef::Path(path) = ty else {
        return None;
    };
    let start = match &path.qself {
        Some(qself) => qself.range.start(),
        None => path.anchor_ranges.first().or(path.ranges.first())?.start(),
    };
    let end = match path.args.last() {
        Some(Some(args)) => args.range.end(),
        _ => path.ranges.last()?.end(),
    };
    Some(TextRange::new(start, end))
}

/// The parts of `written` that stand for the types inside `ty`: its
/// generic arguments, tuple elements or pointee, if written alike.
fn written_parts(written: Option<&TypeRef>) -> Vec<&TypeRef> {
    match written {
        Some(TypeRef::Path(path)) => match path.args.last() {
            Some(Some(args)) => args.types.iter().collect(),
            _ => Vec::new(),
        },
        Some(TypeRef::Tuple(elements)) => elements.iter().collect(),
        Some(
            TypeRef::Ref { pointee, .. }
            | TypeRef::Ptr { pointee, .. }
            | TypeRef::Array { elem: pointee, .. }
            | TypeRef::Slice(pointee),
        ) => vec![&**pointee],
        _ => Vec::new(),
    }
}

/// How `ty`, written as `written` at `range` if known, fails the bounds
/// of the structs it names, given `scope`: each unmet bound once, as its
/// innermost cause (`S: Copy` for `S: Tr` with `impl<T: Copy> Tr for
/// T`), at the innermost type that needs it, and what associated types
/// are not what bounds say.
#[allow(clippy::too_many_arguments)]
fn unmet_struct_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    scope: &WfScope<'_>,
    ty: Ty,
    written: Option<&TypeRef>,
    range: WfRange,
    reported: &mut Vec<Predicate>,
    out: &mut Vec<(TextRange, String)>,
) {
    let parts = written_parts(written);
    let inner = |i: usize| {
        let part = parts.get(i).copied();
        let at = part
            .and_then(written_range)
            .map_or(range, |r| range.inner(r));
        (part, at)
    };
    match ty.kind() {
        TyKind::Adt(adt, args) => {
            for (i, &arg) in args.iter().enumerate() {
                let (part, at) = inner(i);
                unmet_struct_bounds(items, sigs, scope, arg, part, at, reported, out);
            }
            let normalized = |t: Ty| normalize(items, sigs, scope.projections, t);
            let preds = sigs.struct_predicates.get(adt.strukt).into_iter().flatten();
            for p in preds {
                let p = p.subst(args);
                // An associated type whose trait does not hold is
                // reported itself, as an error type.
                if scope.aliases
                    && std::iter::once(p.self_ty)
                        .chain(p.trait_ref.args.iter().copied())
                        .any(|t| broken_alias(items, sigs, scope.env, t))
                {
                    continue;
                }
                let p = normalize_predicate(items, sigs, p);
                let p = Predicate {
                    self_ty: normalized(p.self_ty),
                    trait_ref: TraitRef {
                        args: crate::ty::map_list(p.trait_ref.args, &normalized),
                        ..p.trait_ref
                    },
                };
                let proof = RigidSolver::new(
                    items,
                    sigs,
                    scope.env,
                    scope.projections,
                    &scope.unsized_params,
                );
                if let Some((leaf, message)) = scoped_failure(items, sigs, &proof, p, || {
                    flux_solve::traits::evaluate_in(
                        items,
                        sigs,
                        scope.env,
                        &scope.unsized_params,
                        p,
                    )
                }) && !reported.contains(&leaf)
                {
                    reported.push(leaf);
                    out.push((range.whole.unwrap_or(range.bound), message));
                }
            }

            for q in sigs
                .struct_projections
                .get(adt.strukt)
                .into_iter()
                .flatten()
            {
                let q = q.subst(args);
                let alias = q.alias.map_args(&normalized);
                // Without the trait, there is no associated type (E0277).
                let goal = Predicate {
                    self_ty: alias.args[0],
                    trait_ref: TraitRef {
                        trait_: alias.trait_,
                        name: alias.trait_name,
                        args: Ty::list(&alias.args[1..]),
                    },
                };
                let proof = RigidSolver::new(
                    items,
                    sigs,
                    scope.env,
                    scope.projections,
                    &scope.unsized_params,
                );
                if proof.evaluate(goal) != Evaluation::Proven {
                    continue;
                }
                let found = normalized(Ty::alias(alias));
                let expected = normalized(q.ty);
                // A conditional impl may need bounds from this signature,
                // such as Send and Sync on the fields of its receiver.
                if found != expected
                    && found != Ty::ERROR
                    && expected != Ty::ERROR
                    && proof.normalize_ty(found, None) != proof.normalize_ty(expected, None)
                {
                    out.push((
                        range.whole.unwrap_or(range.projection),
                        format!(
                            "type mismatch resolving `{} == {expected}`",
                            Ty::alias(alias)
                        ),
                    ));
                }
            }
        }
        // An associated type needs its trait: `<T as Tr>::Out` needs
        // `T: Tr`, at the type, as rustc points.
        TyKind::Alias(alias) if scope.aliases => {
            let qself = match written {
                Some(TypeRef::Path(path)) => path.qself.as_deref(),
                _ => None,
            };
            for (i, &arg) in alias.args.iter().enumerate() {
                // `T` and the trait's arguments, as written.
                let (part, at) = match qself {
                    Some(q) if i == 0 => (Some(&q.ty), range.inner(q.ty_range)),
                    Some(q) => {
                        let args = q.trait_.as_ref().and_then(|t| t.args.last()?.as_ref());
                        match args {
                            Some(a) if i - 1 < a.types.len() => {
                                (Some(&a.types[i - 1]), range.inner(a.ranges[i - 1]))
                            }
                            _ => (None, range),
                        }
                    }
                    None => (None, range),
                };
                unmet_struct_bounds(items, sigs, scope, arg, part, at, reported, out);
            }
            let normalized = |t: Ty| normalize(items, sigs, scope.projections, t);
            let goal = alias_predicate(alias.map_args(normalized));
            let goal = normalize_predicate(items, sigs, goal);
            let proof = RigidSolver::new(
                items,
                sigs,
                scope.env,
                scope.projections,
                &scope.unsized_params,
            );
            let requirements = family_requirements(items, sigs, alias);
            for requirement in requirements.predicates {
                let requirement = normalize_predicate(items, sigs, requirement);
                if let Some((_, message)) = scoped_failure(items, sigs, &proof, requirement, || {
                    flux_solve::traits::evaluate_in(
                        items,
                        sigs,
                        scope.env,
                        &scope.unsized_params,
                        requirement,
                    )
                }) {
                    out.push((range.bound, message));
                }
            }
            for projection in requirements.projections {
                if normalized(Ty::alias(projection.alias)) != normalized(projection.ty) {
                    out.push((
                        range.bound,
                        "associated type family requirements are not satisfied".into(),
                    ));
                }
            }
            if let Some((leaf, message)) = scoped_failure(items, sigs, &proof, goal, || {
                flux_solve::traits::evaluate_in(items, sigs, scope.env, &scope.unsized_params, goal)
            }) && !reported.contains(&leaf)
            {
                reported.push(leaf);
                out.push((range.bound, message));
            }
        }
        TyKind::Tuple(elements) => {
            for (i, &e) in elements.iter().enumerate() {
                let (part, at) = inner(i);
                unmet_struct_bounds(items, sigs, scope, e, part, at, reported, out);
            }
        }
        TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
            let (part, at) = inner(0);
            unmet_struct_bounds(items, sigs, scope, t, part, at, reported, out);
        }
        _ => {}
    }
}

pub(super) fn overflow_message(goal: Predicate) -> String {
    format!("overflow evaluating the requirement `{goal}`")
}

fn scoped_failure(
    items: &ItemTree,
    sigs: &Signatures,
    proof: &RigidSolver<'_>,
    goal: Predicate,
    alternate: impl FnOnce() -> Evaluation,
) -> Option<(Predicate, String)> {
    // Overflow is final, as in rustc: a search that gave up says nothing
    // about the goal.
    let overflow = || Some((goal, overflow_message(goal)));
    match proof.evaluate(goal) {
        Evaluation::Proven => None,
        Evaluation::Overflow => overflow(),
        Evaluation::Unproven => match alternate() {
            Evaluation::Proven => None,
            Evaluation::Overflow => overflow(),
            Evaluation::Unproven => {
                let leaf = unmet_scoped_leaf(items, sigs, proof, goal, 0);
                Some((leaf, unmet(items, leaf)))
            }
        },
    }
}

fn unmet_scoped_leaf(
    items: &ItemTree,
    sigs: &Signatures,
    proof: &RigidSolver<'_>,
    goal: Predicate,
    depth: u32,
) -> Predicate {
    if depth > 32 {
        return goal;
    }
    let mut candidates = sigs
        .impl_index
        .impls_for(items, goal.trait_ref.trait_, goal.self_ty)
        .filter_map(|imp| Some((imp, match_impl_sized(items, sigs, imp, goal, false)?)));
    let (Some((imp, args)), None) = (candidates.next(), candidates.next()) else {
        return goal;
    };
    let implicit = implicit_sized_predicates(items, sigs, &items.impls[imp].generics, 0);
    for p in implicit
        .iter()
        .chain(sigs.impl_predicates.get(imp).into_iter().flatten())
    {
        let p = p.subst(&args);
        let p = Predicate {
            self_ty: proof.normalize_ty(p.self_ty, None),
            trait_ref: TraitRef {
                args: crate::ty::map_list(p.trait_ref.args, |ty| proof.normalize_ty(ty, None)),
                ..p.trait_ref
            },
        };
        if !proof.holds(p, &mut Vec::new()) {
            return unmet_scoped_leaf(items, sigs, proof, p, depth + 1);
        }
    }
    goal
}
