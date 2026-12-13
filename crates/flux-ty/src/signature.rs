//! Resolve and validate item signatures, extending the frozen library tables.
use std::borrow::Cow;

use super::{
    ArgTys, ArrayLens, Builtins, Core, Diagnostic, FnSig, FxHashMap, Generics, ItemCounts, ItemLoc,
    ItemTree, LenValues, Mutability, OnceLock, Owner, Predicate, Signatures, Symbol, TextRange,
    TraitSig, Ty, TyKind, TypeRef, TypeScope, alias_cache, check_alias, check_const_params,
    check_type_defaults, constrains_param, contains, core_lens_values, discriminant_ty,
    duplicate_assoc_items, generic_consts, generic_names, impl_type, kw, not_sync, opaque_sigs,
    param_const_ty, params_of, regions, resolve_generic_arg, resolve_or_report, resolve_predicates,
    resolve_type, self_ty, supported_union_member, traits, unsized_argument, unsized_error,
    uses_param,
};
use flux_hir::FileId;
use flux_solve::{is_lang_struct, maybe_unsized, unsized_params};

/// The signature of every function and the field types of every struct
/// in `items`.
pub fn signatures(items: &ItemTree) -> (Signatures, Vec<Diagnostic>) {
    signatures_checked(items, false, None)
}

/// Like [`signatures`]; `check_core` checks `core`'s `impl` blocks
/// against their traits too, which its tests do instead of every build.
///
/// `core`'s signatures are resolved once per process; a program's are
/// resolved after them, unless `check_core` resolves everything again.
///
/// The lengths of array types named by constants (`[u8; N]`) are taken
/// from `lens`; those it does not know make the types errors, and are
/// noted in it as missing.
pub fn signatures_checked(
    items: &ItemTree,
    check_core: bool,
    lens: Option<&ArrayLens<'_>>,
) -> (Signatures, Vec<Diagnostic>) {
    let core = items.core;
    if check_core || core == ItemCounts::default() {
        let checked = if check_core { 0 } else { core.impls };
        // `core`'s lengths are known without evaluation, as where its
        // signatures are shared.
        let known = match lens {
            None if core != ItemCounts::default() => core_lens_values(),
            _ => LenValues::default(),
        };
        let arg_tys = ArgTys::default();
        let core_lens = ArrayLens::new(&known, &arg_tys);
        let (mut sigs, diagnostics) = extend_signatures(
            items,
            Signatures::default(),
            ItemCounts::default(),
            checked,
            lens.or(Some(&core_lens)),
        );
        if lens.is_none() {
            sigs.array_lens = known;
        }
        return (sigs, diagnostics);
    }
    let (core_sigs, core_diagnostics) = core_signatures();
    let sigs = core_sigs.fork_for_extension();
    let mut diagnostics = core_diagnostics.clone();
    let (sigs, more) = extend_signatures(items, sigs, core, core.impls, lens);
    diagnostics.extend(more);
    (sigs, diagnostics)
}

/// Resolves signatures only for source items appended after checked dependencies.
/// `from` is the item count before source collection. Existing hidden types and
/// region rows remain in `seed`. The lookup indexes are extended for the graph.
pub fn signatures_from(
    items: &ItemTree,
    seed: Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
) -> (Signatures, Vec<Diagnostic>) {
    if let Some(lens) = lens {
        return extend_signatures(items, seed, from, from.impls, Some(lens));
    }
    let values = seed.array_lens.clone();
    let arg_tys = seed.arg_tys.clone();
    let lens = ArrayLens::new(&values, &arg_tys);
    extend_signatures(items, seed, from, from.impls, Some(&lens))
}

/// Checks a free function appended to a checked item tree. Only the value
/// namespace gains a binding, so the trait lookup indexes stay valid.
pub fn signatures_with_appended_function(
    items: &ItemTree,
    prior: &Signatures,
    from: ItemCounts,
    lens: &ArrayLens<'_>,
) -> (Signatures, Vec<Diagnostic>) {
    let mut sigs = prior.clone();
    sigs.type_ids = prior.type_ids.fork();
    extend_signatures_with_indexes(items, sigs, from, from.impls, Some(lens), false)
}

/// The signatures of [`Core`]'s items, its `impl` blocks unchecked as in
/// every build, resolved the first time they are asked for.
pub(super) fn core_signatures() -> &'static (Signatures, Vec<Diagnostic>) {
    static CORE: OnceLock<(Signatures, Vec<Diagnostic>)> = OnceLock::new();
    CORE.get_or_init(|| {
        let items = &Core::get().items;
        let unchecked = items.impls.len() as u32;
        let known = core_lens_values();
        let arg_tys = ArgTys::default();
        let lens = ArrayLens::new(&known, &arg_tys);
        let (mut sigs, diagnostics) = extend_signatures(
            items,
            Signatures::default(),
            ItemCounts::default(),
            unchecked,
            Some(&lens),
        );
        debug_assert!(
            lens.missing.borrow().is_empty(),
            "core's array lengths name only constants whose values are literals"
        );
        sigs.array_lens = known;
        sigs.freeze();
        (sigs, diagnostics)
    })
}

/// Resolves the signatures of `items` from `from` on, given `sigs`, the
/// signatures of those before, which do not depend on them, and checks
/// them; the `impl` blocks from `checked_impls` on are checked against
/// their traits.
pub(super) fn extend_signatures(
    items: &ItemTree,
    sigs: Signatures,
    from: ItemCounts,
    checked_impls: u32,
    lens: Option<&ArrayLens<'_>>,
) -> (Signatures, Vec<Diagnostic>) {
    extend_signatures_with_indexes(items, sigs, from, checked_impls, lens, true)
}

fn extend_signatures_with_indexes(
    items: &ItemTree,
    mut sigs: Signatures,
    from: ItemCounts,
    checked_impls: u32,
    lens: Option<&ArrayLens<'_>>,
    refresh_builtins: bool,
) -> (Signatures, Vec<Diagnostic>) {
    let mut reported = Vec::new();
    let mut diagnostics = Vec::new();
    init_signature_types(
        items,
        &mut sigs,
        from,
        lens,
        &mut reported,
        refresh_builtins,
    );
    let _aliases = alias_cache::reuse_aliases(items, &sigs.trait_defaults);
    resolve_signature_types(items, &mut sigs, from, lens, &mut reported);
    validate_signatures(
        items,
        &mut sigs,
        from,
        checked_impls,
        lens,
        &mut diagnostics,
        &mut reported,
    );
    (sigs, diagnostics)
}

/// Prepares incremental indexes and trait defaults before alias caching starts.
pub(super) fn init_signature_types(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
    refresh_builtins: bool,
) {
    sigs.traits_in_scope.append(items);
    if refresh_builtins {
        sigs.builtins = Builtins::of(items);
    }
    if let Some(lens) = lens {
        // Independent signature checks must reconstruct types with the same
        // constant values and argument types as the initial resolution.
        sigs.array_lens
            .extend(lens.values.iter().map(|(&id, &value)| (id, value)));
        sigs.arg_tys
            .extend(lens.arg_tys.iter().map(|(&id, &ty)| (id, ty)));
    }
    // Traits' defaults first: bounds anywhere may leave them out.
    trait_defaults(items, sigs, from, lens, reported);
}

/// Phase A of signature resolution: resolves type aliases, trait/impl headers,
/// struct fields, constants and function signatures (everything needed to
/// discover and evaluate const array lengths).
pub(super) fn resolve_signature_types(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    alias_cache::expand_aliases(
        items,
        from.type_aliases as usize,
        lens,
        &sigs.trait_defaults,
    );
    trait_headers(items, sigs, from, lens, reported);
    // Impl self types may name outputs inherited from traits declared in
    // this source graph, so resolve them after the trait headers exist.
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let ty = impl_type(items, sigs, imp, lens, reported);
        sigs.impls.insert(id, ty);
    }
    if (from.impls as usize) < items.impls.len() || sigs.impl_index.is_empty() {
        sigs.impl_index.append(items, &sigs.impls);
    }
    struct_fields(items, sigs, from, lens, reported);
    impl_headers(items, sigs, from, lens, reported);
    const_types(items, sigs, from, lens, reported);
    fn_signatures(items, sigs, from, lens, reported);
}

/// Phase B of signature resolution: runs layout, alias, region, well-formedness,
/// coherence, union, cycle, size and ABI validation once array lengths converge.
pub(super) fn validate_signatures(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    checked_impls: u32,
    lens: Option<&ArrayLens<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
    reported: &mut Vec<Diagnostic>,
) {
    check_struct_layouts(items, sigs, from, reported);
    for (id, i, message) in unused_params(items, sigs, from) {
        let s = &items.structs[id];
        error(
            diagnostics,
            s.loc.file,
            s.generics.params[i].range,
            &message,
        );
    }
    for (id, alias) in items.type_aliases.iter().skip(from.type_aliases as usize) {
        check_alias(items, id, alias, lens, sigs, reported);
    }
    regions::resolve_regions(items, sigs, from, reported);
    traits::check_well_formed(items, sigs, from, reported);
    duplicate_assoc_items(items, sigs, reported, from.impls as usize);
    let deferred = traits::check_impls(items, sigs, reported, checked_impls);
    sigs.pending_impl_return_auto_traits.extend(deferred);
    sigs.pending_auto_trait_proofs |= !sigs.pending_impl_return_auto_traits.is_empty();
    // Union fields are checked after all signatures and impl predicates exist:
    // a concrete generic struct's Copy impl may depend on its arguments.
    check_unions(items, sigs, from, reported);
    sigs.cyclic |= traits::check_supertrait_cycles(items, sigs, reported, from);
    traits::check_trivial_bounds(items, sigs, reported, from);
    check_impl_params(items, sigs, from, diagnostics);
    check_sizes(items, sigs, from, diagnostics);
    check_c_abi(items, sigs, from, diagnostics);
    diagnostics.append(reported);
    regions::check_trait_admission(items, sigs, from, diagnostics);
    crate::sized_dispatch::validate(items, sigs, diagnostics);
}

fn error(diagnostics: &mut Vec<Diagnostic>, file: FileId, range: TextRange, message: &str) {
    diagnostics.push(Diagnostic {
        file,
        range,
        message: message.to_owned(),
    });
}

fn in_file(errors: Vec<(TextRange, String)>, file: FileId, reported: &mut Vec<Diagnostic>) {
    reported.extend(errors.into_iter().map(|(range, message)| Diagnostic {
        file,
        range,
        message,
    }));
}

fn resolve(
    items: &ItemTree,
    loc: ItemLoc,
    ty: &TypeRef,
    scope: TypeScope<'_>,
    range: TextRange,
    reported: &mut Vec<Diagnostic>,
) -> Ty {
    let start = reported.len();
    let ty = resolve_or_report(items, loc.module, ty, scope, range, reported);
    for d in &mut reported[start..] {
        d.file = loc.file;
    }
    ty
}

/// The defaults of traits' parameters.
fn trait_defaults(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    let mut defaults = std::mem::take(&mut sigs.trait_defaults);
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let generics = generic_names(items, Some(Owner::Trait(id)), &Generics::default());
        let consts = generic_consts(
            items,
            t.loc.module,
            Some(Owner::Trait(id)),
            &Generics::default(),
        );
        let scope = TypeScope {
            self_ty: Some(Ty::param(0, kw::SelfUpper)),
            generics: &generics,
            consts: &consts,
            signature_of: Some("traits"),
            lens,
            ..TypeScope::default()
        };
        let mut errors = Vec::new();
        let resolved: Box<[Option<Ty>]> = t
            .generics
            .params
            .iter()
            .map(|p| {
                let (ty, range) = p.default.as_ref()?;
                Some(resolve_generic_arg(
                    items,
                    t.loc.module,
                    t.loc.module,
                    Some(p),
                    ty,
                    scope,
                    *range,
                    &mut errors,
                ))
            })
            .collect();
        in_file(errors, t.loc.file, reported);
        defaults.insert(id, resolved);
    }
    sigs.trait_defaults = defaults;
}

/// Traits' bounds and associated types.
fn trait_headers(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let generics = generic_names(items, Some(Owner::Trait(id)), &Generics::default());
        let consts = generic_consts(
            items,
            t.loc.module,
            Some(Owner::Trait(id)),
            &Generics::default(),
        );
        let self_param = Ty::param(0, kw::SelfUpper);
        let bounds = [flux_solve::traits::trait_self_predicate(items, id)];
        let mut errors = Vec::new();
        check_const_params(items, t.loc.module, &t.generics, &generics, &mut errors);
        in_file(errors, t.loc.file, reported);
        let scope = TypeScope {
            self_ty: Some(self_param),
            generics: &generics,
            consts: &consts,
            signature_of: Some("traits"),
            bounds: &bounds,
            defaults: Some(&sigs.trait_defaults),
            struct_fields: Some(&sigs.structs),
            lens,
            ..TypeScope::default()
        };
        let mut errors = Vec::new();
        // A supertrait argument may project from an owner parameter bound,
        // e.g. `trait V<M: Machine>: Lane<M::Word>`. Seed that context before
        // resolving edges; the final pass below reports predicate errors.
        let header = resolve_predicates(
            items,
            sigs,
            t.loc.module,
            &t.generics,
            scope,
            &mut Vec::new(),
        );
        let header_bounds: Vec<_> = bounds.iter().chain(&header.predicates).copied().collect();
        let header_bounds = flux_solve::traits::elaborate(sigs, &header_bounds);
        let scope = TypeScope {
            bounds: &header_bounds,
            ..scope
        };
        let mut supertraits = Vec::new();
        let mut projections = Vec::new();
        let mut implied = Vec::new();
        for b in t.supertraits.iter() {
            if let Some((trait_ref, bindings)) =
                traits::resolve_bound(items, t.loc.module, b, self_param, scope, &mut errors)
            {
                supertraits.push(trait_ref);
                implied.extend(bindings.iter().copied());
                projections.extend(bindings);
            }
        }
        // This trait is not installed in `sigs` yet. Make its already resolved
        // supertraits available to projections in the where-clause itself.
        let declared_bounds: Vec<_> = header_bounds
            .iter()
            .copied()
            .chain(supertraits.iter().map(|tr| tr.with_self(self_param)))
            .collect();
        let declared_bounds = flux_solve::traits::elaborate(sigs, &declared_bounds);
        let scope = TypeScope {
            bounds: &declared_bounds,
            ..scope
        };
        let mut predicates = Vec::new();
        let resolved =
            resolve_predicates(items, sigs, t.loc.module, &t.generics, scope, &mut errors);
        let mut projected_supertraits = Vec::new();
        if resolved.predicates.len() == t.generics.predicates.len() {
            for (written, &predicate) in t.generics.predicates.iter().zip(&resolved.predicates) {
                if written.ty.is_associated_bound_on_self() {
                    projected_supertraits.push(predicate);
                    let regionful = !written.bound.bound_lifetimes.is_empty()
                        || !items.traits[predicate.trait_ref.trait_]
                            .generics
                            .lifetimes
                            .is_empty()
                        || (regions::slots(items, predicate.self_ty) != 0
                            && !nested_associated_supertrait_subject(&written.ty))
                        || predicate
                            .trait_ref
                            .args
                            .iter()
                            .any(|&ty| regions::slots(items, ty) != 0);
                    let Some((_, bindings)) = traits::resolve_bound(
                        items,
                        t.loc.module,
                        &written.bound,
                        predicate.self_ty,
                        scope,
                        &mut Vec::new(),
                    ) else {
                        continue;
                    };
                    if regionful || bindings.iter().any(|q| regions::slots(items, q.ty) != 0) {
                        errors.push((
                            written.bound.range,
                            "lifetime arguments in associated supertrait bounds are not supported yet".into(),
                        ));
                    }
                    implied.extend(bindings);
                }
            }
        }
        for outlives in &t.generics.type_outlives {
            if outlives.ty.is_associated_bound_on_self() {
                errors.push((
                    outlives.lifetime.range,
                    "associated supertrait outlives bounds are not supported yet".into(),
                ));
            }
        }
        // `where Self: Sup` is a supertrait too.
        for p in resolved.predicates {
            if p.self_ty == self_param {
                supertraits.push(p.trait_ref);
            } else {
                predicates.push(p);
            }
        }
        implied.extend(
            resolved
                .projections
                .iter()
                .filter(|p| p.alias.args[0] == self_param),
        );
        projections.extend(resolved.projections);
        let header_projections = projections.clone().into_boxed_slice();
        let owner_bounds: Vec<_> = bounds
            .iter()
            .copied()
            .chain(predicates.iter().copied())
            .chain(
                supertraits
                    .iter()
                    .map(|trait_ref| trait_ref.with_self(self_param)),
            )
            .collect();
        let owner_bounds = flux_solve::traits::elaborate(sigs, &owner_bounds);
        let scope = TypeScope {
            bounds: &owner_bounds,
            ..scope
        };

        let mut type_bounds = Vec::new();
        let mut families = Vec::new();
        for ty in &t.types {
            let owner = Some(Owner::Trait(id));
            let names = generic_names(items, owner, &ty.generics);
            let consts = generic_consts(items, t.loc.module, owner, &ty.generics);
            let parameters = unsized_params(items, owner, &ty.generics);
            let family_scope = TypeScope {
                generics: &names,
                consts: &consts,
                unsized_params: &parameters,
                ..scope
            };
            check_family_names(&t.generics, &ty.generics, &mut errors);
            check_const_params(items, t.loc.module, &ty.generics, &names, &mut errors);
            let resolved = resolve_predicates(
                items,
                sigs,
                t.loc.module,
                &ty.generics,
                family_scope,
                &mut errors,
            );
            let family_bounds: Vec<_> = owner_bounds
                .iter()
                .chain(&resolved.predicates)
                .copied()
                .collect();
            let family_bounds = flux_solve::traits::elaborate(sigs, &family_bounds);
            let family_scope = TypeScope {
                bounds: &family_bounds,
                in_associated_output_bound: true,
                ..family_scope
            };
            let mut alias =
                flux_solve::traits::alias_of(items, bounds[0].trait_ref, self_param, ty.name);
            alias.family_args = Ty::list(&params_of(&ty.generics, generics.len()));
            for b in ty.bounds.iter() {
                if let Some((trait_ref, bindings)) = traits::resolve_bound(
                    items,
                    t.loc.module,
                    b,
                    Ty::alias(alias),
                    family_scope,
                    &mut errors,
                ) {
                    type_bounds.push((ty.name, trait_ref));
                    implied.extend(bindings.iter().copied());
                    projections.extend(bindings);
                }
            }
            families.push((
                ty.name,
                traits::AssociatedTypeSig {
                    owner_params: generics.len() as u32,
                    lifetimes: ty.generics.lifetimes.len() as u32,
                    params: ty
                        .generics
                        .params
                        .iter()
                        .map(|p| param_const_ty(items, t.loc.module, p))
                        .collect(),
                    predicates: resolved.predicates.into(),
                    projections: resolved.projections.into(),
                },
            ));
        }
        in_file(errors, t.loc.file, reported);
        let defaults = sigs.trait_defaults.get(id).cloned().unwrap_or_default();
        sigs.traits.insert(
            id,
            TraitSig {
                families: families.into(),
                supertraits: supertraits.into(),
                projected_supertraits: projected_supertraits.into(),
                defaults,
                type_bounds: type_bounds.into(),
                implied: implied.into(),
                header_projections,
            },
        );
        sigs.trait_predicates.insert(id, predicates.into());
        if !projections.is_empty() {
            sigs.trait_projections.insert(id, projections.into());
        }
    }
}

/// Structs' bounds, then their fields, in which `T::Out` may name the
/// associated type of a bound on `T`.
fn struct_fields(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, s) in items.structs.iter().skip(from.structs as usize) {
        if s.is_union {
            sigs.unions.insert(id);
        }
        let generics: Vec<Symbol> = s.generics.params.iter().map(|p| p.name).collect();
        let consts: Vec<Option<Ty>> = s
            .generics
            .params
            .iter()
            .map(|p| param_const_ty(items, s.loc.module, p))
            .collect();
        let unsized_params = unsized_params(items, None, &s.generics);
        let scope = TypeScope {
            self_ty: Some(Ty::adt(id, s.name, &params_of(&s.generics, 0))),
            generics: &generics,
            consts: &consts,
            unsized_params: &unsized_params,
            signature_of: Some("structs"),
            defer_projection_sizes: true,
            defaults: Some(&sigs.trait_defaults),
            struct_fields: Some(&sigs.structs),
            lens,
            ..TypeScope::default()
        };
        let mut errors = Vec::new();
        check_const_params(items, s.loc.module, &s.generics, &generics, &mut errors);
        let own = resolve_predicates(items, sigs, s.loc.module, &s.generics, scope, &mut errors);
        in_file(errors, s.loc.file, reported);
        let bounds = flux_solve::traits::elaborate(sigs, &own.predicates);
        let scope = TypeScope {
            bounds: &bounds,
            ..scope
        };
        let mut default_errors = Vec::new();
        check_type_defaults(items, &s.generics, s.loc.module, scope, &mut default_errors);
        in_file(default_errors, s.loc.file, reported);
        let mut starts = Vec::new();
        let mut fields: Vec<Ty> = Vec::new();
        for v in 0..s.variant_count() as u32 {
            starts.push(fields.len() as u32);
            let variant = s.variant(v).fields;
            fields.extend(
                variant
                    .iter()
                    .map(|f| resolve(items, s.loc, &f.ty, scope, f.range, reported)),
            );
        }
        starts.push(fields.len() as u32);
        sigs.structs.insert(id, Ty::list(&fields));
        if s.is_enum() {
            sigs.variant_starts.insert(id, starts.into());
            sigs.discriminants.insert(id, discriminant_ty(items, id));
        }
        if !own.predicates.is_empty() {
            sigs.struct_predicates.insert(id, own.predicates.into());
        }
        if !own.projections.is_empty() {
            sigs.struct_projections.insert(id, own.projections.into());
        }
    }
    sigs.projecting_structs = Default::default();
}

/// The traits, bounds and associated types of `impl` blocks.
fn impl_headers(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        if imp.trait_ref.is_none() && imp.generics.predicates.is_empty() {
            continue;
        }
        let generics = generic_names(items, Some(Owner::Impl(id)), &Generics::default());
        let consts = generic_consts(
            items,
            imp.module,
            Some(Owner::Impl(id)),
            &Generics::default(),
        );
        let unsized_params = unsized_params(items, Some(Owner::Impl(id)), &Generics::default());
        let self_ty = sigs.impls[id];
        let scope = TypeScope {
            self_ty: Some(self_ty),
            generics: &generics,
            consts: &consts,
            unsized_params: &unsized_params,
            signature_of: Some("implementations"),
            defaults: Some(&sigs.trait_defaults),
            struct_fields: Some(&sigs.structs),
            lens,
            ..TypeScope::default()
        };
        let mut errors = Vec::new();
        let mut self_trait = None;
        let mut projections = Vec::new();
        let resolved =
            resolve_predicates(items, sigs, imp.module, &imp.generics, scope, &mut errors);
        let bounds = flux_solve::traits::elaborate(sigs, &resolved.predicates);
        let scope = TypeScope {
            bounds: &bounds,
            ..scope
        };
        if let (Some(t), Some(bound)) = (imp.trait_, &imp.trait_ref)
            && let Some((trait_ref, bindings)) =
                traits::trait_ref(items, imp.module, t, bound, self_ty, scope, &mut errors)
        {
            sigs.impl_traits.insert(id, trait_ref);
            self_trait = Some(trait_ref);
            // `impl Tr<Out = i32> for S` says nothing: its block does.
            if !bindings.is_empty() {
                for args in bound.path.args.iter().flatten() {
                    for b in args.bindings.iter() {
                        errors.push((b.range(), flux_hir::MISPLACED_BINDING.into()));
                    }
                }
            }
        }
        projections.extend(resolved.projections);
        let (self_supertraits, self_inherited_types) = if imp.types.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let supertraits =
                flux_solve::traits::associated_self_bounds(sigs, self_trait, Some(self_ty));
            let inherited =
                flux_solve::traits::associated_self_types(items, sigs, &supertraits, None);
            (supertraits, inherited)
        };
        let scope = TypeScope {
            bounds: &bounds,
            self_impl: Some(id),
            self_trait,
            self_supertraits: &self_supertraits,
            self_inherited_types: &self_inherited_types,
            ..scope
        };
        let mut types = Vec::new();
        let mut families = Vec::new();
        for definition in &imp.types {
            let owner = Some(Owner::Impl(id));
            let names = generic_names(items, owner, &definition.generics);
            let consts = generic_consts(items, imp.module, owner, &definition.generics);
            let parameters = flux_solve::unsized_params(items, owner, &definition.generics);
            let family_scope = TypeScope {
                generics: &names,
                consts: &consts,
                unsized_params: &parameters,
                ..scope
            };
            check_family_names(&imp.generics, &definition.generics, &mut errors);
            check_const_params(items, imp.module, &definition.generics, &names, &mut errors);
            let resolved = resolve_predicates(
                items,
                sigs,
                imp.module,
                &definition.generics,
                family_scope,
                &mut errors,
            );
            let family_bounds: Vec<_> =
                bounds.iter().chain(&resolved.predicates).copied().collect();
            let family_bounds = flux_solve::traits::elaborate(sigs, &family_bounds);
            let family_scope = TypeScope {
                bounds: &family_bounds,
                ..family_scope
            };
            let ty = resolve_type(
                items,
                imp.module,
                &definition.ty,
                family_scope,
                definition.ty_range,
                &mut errors,
            );
            types.push((definition.name, ty));
            families.push((
                definition.name,
                traits::AssociatedTypeSig {
                    owner_params: generics.len() as u32,
                    lifetimes: definition.generics.lifetimes.len() as u32,
                    params: definition
                        .generics
                        .params
                        .iter()
                        .map(|p| param_const_ty(items, imp.module, p))
                        .collect(),
                    predicates: resolved.predicates.into(),
                    projections: resolved.projections.into(),
                },
            ));
        }
        sigs.impl_families.insert(id, families.into());
        in_file(errors, imp.file, reported);
        if !types.is_empty() {
            sigs.impl_types.insert(id, types.into());
        }
        if !resolved.predicates.is_empty() {
            sigs.impl_predicates.insert(id, resolved.predicates.into());
        }
        if !projections.is_empty() {
            sigs.impl_projections.insert(id, projections.into());
        }
    }
}

/// Checks `repr(transparent)` and where unsized fields are.
fn check_struct_layouts(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, data) in items.structs.iter().skip(from.structs as usize) {
        let parameters = unsized_params(items, None, &data.generics);
        let bounds = flux_solve::traits::elaborate(
            sigs,
            sigs.struct_predicates
                .get(id)
                .map_or(&[][..], |bounds| bounds),
        );
        let mut projections = sigs
            .struct_projections
            .get(id)
            .map_or_else(Vec::new, |p| p.to_vec());
        projections.extend(flux_solve::traits::implied_projections(sigs, &bounds));
        let normalize = |ty: Ty| {
            if ty.has_aliases() {
                flux_solve::traits::normalize(items, sigs, &projections, ty)
            } else {
                ty
            }
        };
        if data.repr_transparent {
            let fields = sigs.structs[id];
            let nontrivial = fields
                .iter()
                .filter(|&&ty| {
                    transparent_field_shape(items, sigs, normalize(ty), &mut Vec::new())
                        != (true, true)
                })
                .count();
            if nontrivial > 1 {
                let mut error = Diagnostic::new(
                    data.name_range,
                    "transparent structs may have only one field with nonzero size or alignment greater than one",
                );
                error.file = data.loc.file;
                reported.push(error);
            }
        }
        for variant in 0..data.variant_count() as u32 {
            let fields = flux_solve::variant_fields(
                sigs,
                Ty::adt(id, data.name, &params_of(&data.generics, 0)),
                variant,
            )
            .unwrap_or_default();
            for (index, &ty) in fields.iter().enumerate() {
                let ty = normalize(ty);
                let scope = TypeScope {
                    struct_fields: Some(&sigs.structs),
                    unsized_params: &parameters,
                    bounds: &bounds,
                    size_sigs: Some(sigs),
                    ..TypeScope::default()
                };
                if let Some(arg) = unsized_argument(items, scope, ty) {
                    let mut error = Diagnostic::new(
                        data.variant(variant).fields[index].range,
                        unsized_error(arg),
                    );
                    error.file = data.loc.file;
                    reported.push(error);
                }
                if maybe_unsized(items, sigs, ty, &parameters, &bounds) {
                    let valid_tail = !data.is_enum() && !data.is_union && index + 1 == fields.len();
                    let message = if !valid_tail {
                        Some("only the last field of a struct may be unsized")
                    } else {
                        None
                    };
                    if let Some(message) = message {
                        let mut error =
                            Diagnostic::new(data.variant(variant).fields[index].range, message);
                        error.file = data.loc.file;
                        reported.push(error);
                    }
                }
            }
        }
    }
}

/// The types of constants and statics.
fn const_types(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, konst) in items.consts.iter().skip(from.consts as usize) {
        // A discriminant has the enum's `repr` type.
        if let Some((strukt, _)) = konst.discriminant {
            sigs.consts
                .insert(id, Ty::int(discriminant_ty(items, strukt)));
            continue;
        }
        // A const generic argument has its parameter's type, known once
        // the path it is in is resolved.
        if konst.anon.is_some_and(|a| a.is_arg) {
            let ty = lens.and_then(|l| l.arg_ty(id)).unwrap_or(Ty::ERROR);
            sigs.consts.insert(id, ty);
            continue;
        }
        let generics = generic_names(items, konst.owner, &Generics::default());
        // Its owner's bounds, for `Self::A` or `T::A` in its type.
        let bounds = flux_solve::traits::elaborate(
            sigs,
            &flux_solve::traits::owner_predicates(items, sigs, konst.owner),
        );
        let self_trait = konst
            .owner
            .and_then(Owner::as_impl)
            .and_then(|imp| sigs.impl_traits.get(imp).copied());
        let self_supertraits = flux_solve::traits::associated_self_bounds(
            sigs,
            self_trait,
            self_ty(sigs, konst.owner),
        );
        let self_inherited_types =
            flux_solve::traits::associated_self_types(items, sigs, &self_supertraits, None);
        let scope = TypeScope {
            opaque_self: None,
            self_ty: self_ty(sigs, konst.owner),
            self_impl: konst.owner.and_then(Owner::as_impl),
            self_supertraits: &self_supertraits,
            self_inherited_types: &self_inherited_types,
            generics: &generics,
            consts: &[],
            signature_of: Some(match (konst.owner, konst.is_static) {
                (Some(_), _) => "associated constants",
                (None, Some(_)) => "static variables",
                (None, None) => "constants",
            }),
            bounds: &bounds,
            lifetime_bounds: &[],
            in_fn_pointer: false,
            defer_projection_sizes: false,
            size_sigs: Some(sigs),
            in_trait_bound: false,
            in_associated_output_bound: false,
            self_trait: konst
                .owner
                .and_then(Owner::as_impl)
                .and_then(|imp| sigs.impl_traits.get(imp).copied()),
            self_types: &[],
            defaults: Some(&sigs.trait_defaults),
            struct_fields: Some(&sigs.structs),
            lens,
            function: None,
            unsized_params: &[],
        };
        let mut ty = resolve(items, konst.loc, &konst.ty, scope, konst.ty_range, reported);
        if scope.is_unsized(items, ty) {
            let mut d = Diagnostic::new(konst.ty_range, unsized_error(ty));
            d.file = konst.loc.file;
            reported.push(d);
            ty = Ty::ERROR;
        }
        if let Some(mutable) = konst.is_static
            && konst.extern_symbol.is_none()
        {
            let mut error = |message: String| {
                reported.push(Diagnostic {
                    file: konst.loc.file,
                    range: konst.ty_range,
                    message,
                });
            };
            fn mutable_ref(ty: Ty) -> bool {
                match ty.kind() {
                    TyKind::Ref(Mutability::Mut, _) => true,
                    TyKind::FnDef(_) | TyKind::FnPtr(_) => false,
                    _ => ty.children().any(mutable_ref),
                }
            }
            if mutable_ref(ty) {
                error("mutable references in statics are not supported yet".to_owned());
            } else if !mutable && let Some(pointer) = not_sync(items, sigs, ty, &mut Vec::new()) {
                // Name the innermost failing type, including a trait
                // object's lifetime bound as rustc does.
                let name = if pointer.is_dyn() {
                    format!("({pointer} + 'static)")
                } else {
                    pointer.to_string()
                };
                error(format!("`{name}` cannot be shared between threads safely"));
            }
        }
        sigs.consts.insert(id, ty);
    }
}

/// Functions' bounds, parameters and return types.
fn fn_signatures(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    lens: Option<&ArrayLens<'_>>,
    reported: &mut Vec<Diagnostic>,
) {
    let mut inherited = None;
    for (id, function) in items.functions.iter().skip(from.functions as usize) {
        let generics = generic_names(items, function.owner, &function.generics);
        let consts = generic_consts(
            items,
            function.loc.module,
            function.owner,
            &function.generics,
        );
        let unsized_params = unsized_params(items, function.owner, &function.generics);
        let mut errors = Vec::new();
        check_const_params(
            items,
            function.loc.module,
            &function.generics,
            &generics,
            &mut errors,
        );
        in_file(errors, function.loc.file, reported);
        // An owner's functions follow each other.
        let inherited = match &mut inherited {
            Some((owner, inherited)) if *owner == function.owner => inherited,
            last => {
                let inherited = Inherited::new(items, sigs, function.owner, &unsized_params);
                &last.insert((function.owner, inherited)).1
            }
        };
        let scope = TypeScope {
            // Tuple constructors reuse their fields' written types. `Self`
            // in those types still names the declaring ADT, not a free function.
            self_ty: self_ty(sigs, function.owner).or_else(|| {
                function.ctor.map(|(strukt, _)| {
                    Ty::adt(
                        strukt,
                        items.structs[strukt].name,
                        &params_of(&function.generics, 0),
                    )
                })
            }),
            self_supertraits: &inherited.self_supertraits,
            self_inherited_types: &inherited.self_inherited_types,
            generics: &generics,
            consts: &consts,
            unsized_params: &unsized_params,
            signature_of: Some("functions"),
            self_impl: items.impl_of(id),
            size_sigs: Some(sigs),
            self_trait: inherited.self_trait,
            self_types: &inherited.self_types,
            defaults: Some(&sigs.trait_defaults),
            struct_fields: Some(&sigs.structs),
            lens,
            ..TypeScope::default()
        };
        // Its bounds first, then its types, in which `T::Out` may name
        // their associated types.
        let mut own = traits::Bounds::default();
        if !function.generics.predicates.is_empty() {
            let scope = TypeScope {
                bounds: &inherited.env,
                ..scope
            };
            let mut errors = Vec::new();
            own = resolve_predicates(
                items,
                sigs,
                function.loc.module,
                &function.generics,
                scope,
                &mut errors,
            );
            in_file(errors, function.loc.file, reported);
        }
        let bounds = if own.predicates.is_empty() {
            Cow::Borrowed(&inherited.env)
        } else {
            let all = [&inherited.bounds[..], &own.predicates].concat();
            Cow::Owned(flux_solve::traits::elaborate(sigs, &all))
        };
        let scope = TypeScope {
            bounds: &bounds,
            ..scope
        };
        // Parameters and return values must be sized where there is a body.
        // A declaration may name any type, as in rustc.
        let sized = |ty: Ty, range: TextRange, reported: &mut Vec<Diagnostic>| {
            // A DST tuple struct has a constructor item but cannot be built
            // by value. Calls are rejected by the ordinary value checks.
            if function.ctor.is_some() || !function.has_body {
                return ty;
            }
            // A parameter keeps its type, which the body's bindings have.
            if matches!(ty.kind(), TyKind::Param(_)) {
                if scope.is_unsized(items, ty) {
                    let mut d = Diagnostic::new(range, unsized_error(ty));
                    d.file = function.loc.file;
                    reported.push(d);
                }
                return ty;
            }
            if scope.is_unsized(items, ty) {
                // A trait object here has its default bound, `'static`,
                // which rustc names.
                let message = if ty.is_dyn() {
                    format!(
                        "the size for values of type `({ty} + 'static)` cannot be known at compilation time"
                    )
                } else {
                    unsized_error(ty)
                };
                let mut d = Diagnostic::new(range, message);
                d.file = function.loc.file;
                reported.push(d);
                return Ty::ERROR;
            }
            ty
        };
        // A tuple struct's constructor has its fields' types, whose
        // errors the struct reports.
        let mut ctor_errors = Vec::new();
        let params: Box<[Ty]> = function
            .params
            .iter()
            .map(|p| {
                let errors = if function.ctor.is_some() {
                    &mut ctor_errors
                } else {
                    &mut *reported
                };
                let ty = resolve(items, function.loc, &p.ty, scope, p.range, errors);
                sized(ty, p.range, reported)
            })
            .collect();
        if function.has_self
            && let (Some(&receiver), Some(self_ty)) = (params.first(), scope.self_ty)
            && !receiver.has_error()
            && flux_solve::receiver_shape(items, receiver, self_ty).is_none()
        {
            let mut projections =
                flux_solve::traits::caller_owner_projections(sigs, function.owner);
            projections.extend_from_slice(&own.projections);
            projections.extend(flux_solve::traits::caller_supertrait_projections(
                sigs, &bounds,
            ));
            let normalize = |ty| {
                flux_solve::traits::normalize_with_memberships(
                    items,
                    sigs,
                    &projections,
                    &bounds,
                    ty,
                )
            };
            let receiver = normalize(receiver);
            let valid = flux_solve::receiver_shape(items, receiver, normalize(self_ty)).is_some();
            if !receiver.has_error() && !valid {
                let mut diagnostic = Diagnostic::new(
                    function.params[0].range,
                    format!("invalid `self` parameter type: `{receiver}`"),
                );
                diagnostic.file = function.loc.file;
                reported.push(diagnostic);
            }
        }
        let ret = if let Some((strukt, _)) = function.ctor {
            // The declaration already identifies the constructor's nominal
            // type, even when a generic parameter shares its name.
            Ty::adt(
                strukt,
                items.structs[strukt].name,
                &crate::params_of(&function.generics, 0),
            )
        } else {
            resolve(
                items,
                function.loc,
                &function.ret,
                TypeScope {
                    function: Some(id),
                    ..scope
                },
                function.ret_range,
                reported,
            )
        };
        let ret = sized(ret, function.ret_range, reported);
        if !function.opaques.is_empty() {
            let mut errors = Vec::new();
            let opaques = opaque_sigs(
                items,
                function,
                TypeScope {
                    function: Some(id),
                    ..scope
                },
                &mut errors,
            );
            in_file(errors, function.loc.file, reported);
            sigs.opaques.insert(id, opaques);
        }
        sigs.fns.insert(id, FnSig { params, ret });
        if !own.predicates.is_empty() {
            sigs.fn_predicates.insert(id, own.predicates.into());
        }
        if !own.projections.is_empty() {
            sigs.fn_projections.insert(id, own.projections.into());
        }
    }
}

/// Checks unions' fields.
fn check_unions(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
    reported: &mut Vec<Diagnostic>,
) {
    for (id, data) in items.structs.iter().skip(from.structs as usize) {
        if !data.is_union {
            continue;
        }
        let env = flux_solve::traits::elaborate(
            sigs,
            sigs.struct_predicates.get(id).map_or(&[][..], |p| p),
        );
        for (index, (field, &ty)) in data.fields.iter().zip(sigs.structs[id]).enumerate() {
            if ty.has_error() {
                continue;
            }
            let ty = flux_solve::traits::normalize(items, sigs, &[], ty);
            let message = if !supported_union_member(
                items,
                sigs,
                id,
                index,
                ty,
                &mut FxHashMap::default(),
                0,
            ) {
                Some("this union field type is not supported yet")
            } else if !matches!(ty.kind(), TyKind::Adt(adt, _) if is_lang_struct(items, adt.strukt, "manually_drop"))
                && (!flux_solve::traits::is_copy(items, sigs, &env, ty)
                    || flux_solve::traits::needs_drop(items, sigs, &env, ty))
            {
                Some("union fields must implement Copy")
            } else {
                None
            };
            if let Some(message) = message {
                let mut d = Diagnostic::new(field.range, message);
                d.file = data.loc.file;
                reported.push(d);
            }
        }
    }
}

/// Reports parameters of `impl` blocks that nothing fixes (E0207).
fn check_impl_params(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (id, imp) in items.impls.iter().skip(from.impls as usize) {
        let ty = sigs.impls[id];
        let trait_args = sigs.impl_traits.get(id).map_or(&[][..], |t| t.args);
        // As in rustc, a parameter an associated type of constrained ones
        // is bound to is constrained too.
        let count = imp.generics.params.len();
        let mut constrained: Vec<bool> = (0..count as u32)
            .map(|i| constrains_param(ty, i) || trait_args.iter().any(|&a| constrains_param(a, i)))
            .collect();
        loop {
            let mut progress = false;
            for p in sigs.impl_projections.get(id).into_iter().flatten() {
                let inputs = (0..count as u32)
                    .filter(|&i| {
                        p.alias
                            .args
                            .iter()
                            .chain(p.alias.family_args)
                            .any(|&a| constrains_param(a, i))
                    })
                    .all(|i| constrained[i as usize]);
                if !inputs {
                    continue;
                }
                for (i, c) in constrained.iter_mut().enumerate() {
                    if !*c && constrains_param(p.ty, i as u32) {
                        *c = true;
                        progress = true;
                    }
                }
            }
            if !progress {
                break;
            }
        }
        for (i, param) in imp.generics.params.iter().enumerate() {
            let constrained = constrained[i];
            if ty != Ty::ERROR && !constrained {
                error(
                    diagnostics,
                    imp.file,
                    param.range,
                    &format!(
                        "the type parameter `{}` is not constrained by the impl trait, self type, or predicates",
                        param.name
                    ),
                );
            }
        }
    }
}

/// Reports structs that contain themselves (E0072).
fn check_sizes(
    items: &ItemTree,
    sigs: &mut Signatures,
    from: ItemCounts,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (id, s) in items.structs.iter().skip(from.structs as usize) {
        let ty = Ty::adt(id, s.name, &params_of(&s.generics, 0));
        if contains(sigs, ty, id) {
            sigs.infinite = true;
            error(
                diagnostics,
                s.loc.file,
                s.def_range,
                &format!("recursive type `{}` has infinite size", s.name),
            );
        }
    }
}

/// Reports C functions with wide pointers flux cannot pass.
fn check_c_abi(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (id, function) in items.functions.iter().skip(from.functions as usize) {
        let sig = &sigs.fns[id];
        let params = function.params.iter().zip(&sig.params);
        if function.abi.is_c() {
            // Check concrete ABI layouts after substitution in codegen. This
            // covers thin references and nullable wrappers through the same
            // route as generic definitions and C function pointers.
            let types = params
                .map(|(p, &ty)| (ty, p.range))
                .chain([(sig.ret, function.ret_range)]);
            for (ty, range) in types {
                let sequence = match ty.kind() {
                    TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => {
                        t.is_unsized() && !matches!(t.kind(), TyKind::Slice(_) | TyKind::Str)
                    }
                    _ => false,
                };
                if sequence {
                    error(
                        diagnostics,
                        function.loc.file,
                        range,
                        "this wide pointer type in the C ABI is not supported yet",
                    );
                }
            }
        }
    }
}

/// What the signatures of one owner's functions share.
struct Inherited {
    self_trait: Option<flux_ty_ir::TraitRef>,
    self_types: Vec<(Symbol, Ty)>,
    self_supertraits: Vec<Predicate>,
    self_inherited_types: Vec<(flux_ty_ir::TraitRef, Symbol, Ty)>,
    /// The owner's bounds, as written and with their supertraits.
    bounds: Vec<Predicate>,
    env: Vec<Predicate>,
}

impl Inherited {
    fn new(
        items: &ItemTree,
        sigs: &Signatures,
        owner: Option<Owner>,
        unsized_params: &[bool],
    ) -> Self {
        let imp = match owner {
            Some(Owner::Impl(imp)) => Some(imp),
            _ => None,
        };
        let self_trait = imp.and_then(|imp| sigs.impl_traits.get(imp).copied());
        let self_types = match (self_trait, imp) {
            (Some(_), Some(imp)) => sigs.impl_types.get(imp).map_or(Vec::new(), |t| t.to_vec()),
            _ => Vec::new(),
        };
        let bounds = flux_solve::traits::owner_predicates(items, sigs, owner);
        let env = flux_solve::traits::elaborate(sigs, &bounds);
        let self_supertraits =
            flux_solve::traits::associated_self_bounds(sigs, self_trait, self_ty(sigs, owner));
        // The first is the trait itself.
        let self_inherited_types = if self_supertraits.len() > 1 {
            let projections = flux_solve::traits::caller_owner_projections_of(items, sigs, owner);
            let proof = flux_solve::traits::RigidSolver::new(
                items,
                sigs,
                &env,
                &projections,
                unsized_params,
            );
            flux_solve::traits::associated_self_types(items, sigs, &self_supertraits, Some(&proof))
        } else {
            Vec::new()
        };
        Self {
            self_trait,
            self_types,
            self_supertraits,
            self_inherited_types,
            bounds,
            env,
        }
    }
}

/// The type parameters no field determines (E0392), of the structs and
/// enums from `from` on, each with what is wrong with it.
fn unused_params(
    items: &ItemTree,
    sigs: &Signatures,
    from: ItemCounts,
) -> Vec<(flux_hir::StructId, usize, String)> {
    /// Whether `ty` uses parameter `index`. `used` has the parameters of
    /// the structs being checked that are used themselves: one passed only
    /// to others is not, however many structs pass it on.
    fn uses(used: &Used, ty: Ty, index: u32) -> bool {
        if !ty.has_params() {
            return false;
        }
        match ty.kind() {
            TyKind::Param(param) => param.index == index,
            TyKind::Adt(adt, args) => args.iter().enumerate().any(|(i, &arg)| {
                used.get(&adt.strukt).is_none_or(|used| used[i]) && uses(used, arg, index)
            }),
            // Its region tables repeat the types the signature has.
            TyKind::FnPtr(sig) => sig.inputs_output.iter().any(|&ty| uses(used, ty, index)),
            _ => ty.children().any(|ty| uses(used, ty, index)),
        }
    }
    type Used = FxHashMap<flux_hir::StructId, Vec<bool>>;
    let new = items.structs.iter().skip(from.structs as usize);
    let mut used: Used = new
        // `PhantomData` acts as if it had its parameter as a field.
        .filter(|&(id, _)| !is_lang_struct(items, id, "phantom_data"))
        .map(|(id, s)| {
            // Const parameters need not be used, as in rustc.
            let consts = s.generics.params.iter().map(|param| param.is_const());
            (id, consts.collect())
        })
        .collect();
    let mut pending: Vec<_> = used.keys().copied().collect();
    pending.sort_by_key(|id| id.index());
    loop {
        let mut progress = false;
        pending.retain(|&id| {
            let mut own = used[&id].clone();
            for (i, own) in own.iter_mut().enumerate() {
                *own |= sigs.structs[id]
                    .iter()
                    .any(|&field| uses(&used, field, i as u32));
            }
            // A stored F also uses T when a declared equality fixes F::Output = T.
            // Ordinary trait arguments do not determine their parameters this way.
            for projection in sigs.struct_projections.get(id).into_iter().flatten() {
                let alias = Ty::alias(projection.alias);
                if (0..own.len()).any(|i| !own[i] && uses_param(alias, i as u32)) {
                    continue;
                }
                for (i, own) in own.iter_mut().enumerate() {
                    *own |= uses_param(projection.ty, i as u32);
                }
            }
            progress |= own != used[&id];
            let unresolved = own.contains(&false);
            used.insert(id, own);
            unresolved
        });
        if !progress {
            break;
        }
    }
    let mut out = Vec::new();
    for id in pending {
        let fields = sigs.structs[id];
        if fields.contains(&Ty::ERROR) {
            continue;
        }
        for (i, param) in items.structs[id].generics.params.iter().enumerate() {
            if !used[&id][i] {
                let recursive = fields.iter().any(|&field| uses_param(field, i as u32));
                let how = if recursive {
                    "only used recursively"
                } else {
                    "never used"
                };
                out.push((id, i, format!("type parameter `{}` is {how}", param.name)));
            }
        }
    }
    out
}

/// Facts guaranteed for every instantiation: zero size and alignment one.
/// Unknown generic fields count as nontrivial, even if one particular use
/// supplies a zero-sized type. Transparent representation is a declaration
/// contract, not an optimization selected separately at each use.
fn transparent_field_shape(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    active: &mut Vec<flux_hir::StructId>,
) -> (bool, bool) {
    match ty.kind() {
        TyKind::Tuple(fields) => fields.iter().fold((true, true), |shape, &field| {
            let field = transparent_field_shape(items, sigs, field, active);
            (shape.0 && field.0, shape.1 && field.1)
        }),
        TyKind::Array(element, count) => {
            let shape = transparent_field_shape(items, sigs, element, active);
            (count.as_usize() == Some(0) || shape.0, shape.1)
        }
        TyKind::Adt(adt, _) => {
            if active.contains(&adt.strukt) {
                return (false, false);
            }
            let data = &items.structs[adt.strukt];
            // Multiple variants need a discriminant. Explicit integer/C
            // representations can also give a single-variant enum a tag.
            if data.is_enum() && data.variant_count() == 0 {
                return (true, data.repr_align <= 1);
            }
            if data.is_enum() && (data.variant_count() != 1 || data.repr.is_some() || data.repr_c) {
                return (false, false);
            }
            active.push(adt.strukt);
            let fields = flux_solve::variant_fields(sigs, ty, 0).unwrap_or_default();
            let shape = fields
                .iter()
                .fold((true, data.repr_align <= 1), |shape, &field| {
                    let field = transparent_field_shape(items, sigs, field, active);
                    (shape.0 && field.0, shape.1 && field.1)
                });
            active.pop();
            shape
        }
        TyKind::FnDef(_) | TyKind::Never => (true, true),
        TyKind::Bool => (false, true),
        TyKind::Int(int) => (false, int.bits() == 8),
        _ => (false, false),
    }
}

/// Family-local binders cannot shadow a parameter of their owning item.
fn check_family_names(owner: &Generics, family: &Generics, errors: &mut Vec<(TextRange, String)>) {
    for parameter in &family.params {
        if owner
            .params
            .iter()
            .any(|outer| outer.name == parameter.name)
        {
            errors.push((
                parameter.range,
                format!("generic parameter `{}` shadows its owner", parameter.name),
            ));
        }
    }
    for lifetime in &family.lifetimes {
        if owner
            .lifetimes
            .iter()
            .any(|outer| outer.name == lifetime.name)
        {
            errors.push((
                lifetime.range,
                format!("lifetime `{}` shadows its owner", lifetime.name),
            ));
        }
    }
}

/// A nested bound's subject carries the inner projection's occurrence,
/// such as `Error: Into<E>` in `type Item: TryFrom<Source, Error: Into<E>>`.
fn nested_associated_supertrait_subject(ty: &TypeRef) -> bool {
    match ty {
        TypeRef::Path(path) => path.qself.as_ref().is_some_and(|outer| {
            outer.associated_bound
                && matches!(&outer.ty, TypeRef::Path(subject) if subject.qself
                    .as_ref()
                    .is_some_and(|inner| inner.associated_bound && inner.trait_.is_none()))
        }),
        _ => false,
    }
}
