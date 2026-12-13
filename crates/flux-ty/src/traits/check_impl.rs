//! Checking `impl` blocks against their traits, `Copy`, and `Drop` rules.

use super::coherence::{check_overlap, orphan_error};
use super::wf::overflow_message;
use super::*;

/// Checks each trait's `impl` blocks against the trait: that they define
/// its required methods and no others, with its signatures; that they
/// are `unsafe` exactly when it is; that their types implement its
/// supertraits; and that no two of them overlap. Only the blocks from
/// index `checked` on are checked: `core`'s are checked by its tests,
/// not on every build.
pub fn check_impls(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    checked: u32,
) -> Vec<(FunctionId, DeferredAutoTrait)> {
    if checked as usize >= items.impls.len() {
        return Vec::new();
    }
    let mut deferred = Vec::new();
    // An `impl` that breaks the orphan rule is left out of the overlap
    // check, which would only name a conflict with the crate that may
    // have the `impl`.
    let mut orphans = FxHashSet::default();
    for (id, imp) in items.impls.iter().skip(checked as usize) {
        if let Some((range, message)) = orphan_error(items, sigs, id) {
            orphans.insert(id);
            diagnostics.push(Diagnostic {
                file: imp.file,
                range,
                message,
            });
        }
    }
    // As in rustc, a trait with conflicting impls, or `Copy` with one
    // for a type that cannot be, has its impls checked no further.
    let mut skipped = check_overlap(items, sigs, diagnostics, checked, &orphans);
    if !items
        .lang_traits
        .get(&flux_intern::sym::drop)
        .is_some_and(|d| skipped.contains(d))
    {
        check_drop_impls(items, sigs, diagnostics, checked);
    }
    if check_copy_impls(items, sigs, diagnostics, checked)
        && let Some(&copy) = items.lang_traits.get(&flux_intern::sym::copy)
    {
        skipped.push(copy);
    }
    for (id, imp) in items.impls.iter() {
        let Some(t) = imp.trait_ else {
            continue;
        };
        if id.index() < checked as usize || skipped.contains(&t) || orphans.contains(&id) {
            continue;
        }
        let mut error = |range: TextRange, message: String| {
            diagnostics.push(Diagnostic {
                file: imp.file,
                range,
                message,
            });
        };
        let data = &items.traits[t];
        // A trait object implements its trait and supertraits itself.
        if let Some(&self_ty) = sigs.impls.get(id)
            && let TyKind::Dynamic(d) = self_ty.kind()
            && flux_solve::objects::supertraits_of(items, d.trait_).contains(&t)
        {
            error(
                imp.def_range,
                format!(
                    "the object type `({self_ty} + 'static)` automatically implements the trait `{}`",
                    data.name
                ),
            );
            continue;
        }
        // Only `core` implements the `Fn`-family traits on stable Rust.
        if flux_ty_ir::is_call_trait(items, t) && !items.is_core(imp.module) {
            let at = imp.trait_ref.as_ref().map_or(imp.def_range, |b| b.range);
            error(
                at,
                format!("manual implementations of `{}` are experimental", data.name),
            );
            continue;
        }
        if is_auto_trait(items, t)
            && !items.is_core(imp.module)
            && !matches!(
                sigs.impls.get(id).map(|ty| ty.kind()),
                Some(TyKind::Adt(..))
            )
        {
            error(
                imp.self_range,
                "auto traits can only be implemented for structs and enums".into(),
            );
        }
        let has_may_dangle = imp.generics.params.iter().any(|p| p.may_dangle)
            || imp.generics.lifetimes.iter().any(|p| p.may_dangle);
        let internal_drop = data.lang == Some(flux_intern::sym::drop) && has_may_dangle;
        if has_may_dangle && (!internal_drop || !imp.is_unsafe) {
            error(
                imp.def_range,
                "`may_dangle` requires an unsafe `Drop` impl".into(),
            );
        }
        match (imp.is_unsafe, data.is_unsafe) {
            (true, false) if !internal_drop => error(
                imp.def_range,
                format!("implementing the trait `{}` is not unsafe", data.name),
            ),
            (false, true) => error(
                imp.def_range,
                format!(
                    "the trait `{}` requires an `unsafe impl` declaration",
                    data.name
                ),
            ),
            _ => {}
        }
        let has_type = |name| data.types.iter().any(|t| t.name == name);
        let has_const = |name| data.konst(items, name).is_some();
        for &f in &imp.functions {
            let function = &items.functions[f];
            match data.function(items, function.name) {
                Some(required) => {
                    check_method(items, sigs, id, f, required, &mut error, &mut deferred)
                }
                None if has_type(function.name) || has_const(function.name) => error(
                    function.item_range,
                    format!(
                        "item `{}` is an associated method, which doesn't match its trait `{}`",
                        function.name, data.name
                    ),
                ),
                None => error(
                    function.item_range,
                    format!(
                        "method `{}` is not a member of trait `{}`",
                        function.name, data.name
                    ),
                ),
            }
        }
        for ty in &imp.types {
            if has_type(ty.name) {
                check_type_bounds(items, sigs, id, ty, &mut error);
            } else if data.value(items, ty.name).is_some() {
                error(
                    ty.item_range,
                    format!(
                        "item `{}` is an associated type, which doesn't match its trait `{}`",
                        ty.name, data.name
                    ),
                );
            } else {
                error(
                    ty.item_range,
                    format!(
                        "type `{}` is not a member of trait `{}`",
                        ty.name, data.name
                    ),
                );
            }
        }
        for &c in &imp.consts {
            let konst = &items.consts[c];
            let Some(name) = konst.name else {
                continue;
            };
            match data.konst(items, name) {
                Some(required) => {
                    // Its type, for the block's types, must be the trait's.
                    let (Some(&trait_ref), Some(&self_ty)) =
                        (sigs.impl_traits.get(id), sigs.impls.get(id))
                    else {
                        continue;
                    };
                    let args: Vec<Ty> = std::iter::once(self_ty)
                        .chain(trait_ref.args.iter().copied())
                        .collect();
                    let projections = sigs.impl_projections.get(id).map_or(&[][..], |p| p);
                    let expected =
                        normalize(items, sigs, projections, sigs.consts[required].subst(&args));
                    let found = normalize(items, sigs, projections, sigs.consts[c]);
                    if expected != found && expected != Ty::ERROR && found != Ty::ERROR {
                        error(
                            konst.ty_range,
                            format!(
                                "implemented const `{name}` has an incompatible type for trait"
                            ),
                        );
                    }
                }
                None if has_type(name) || data.function(items, name).is_some() => error(
                    konst.item_range,
                    format!(
                        "item `{name}` is an associated const, which doesn't match its trait `{}`",
                        data.name
                    ),
                ),
                None => error(
                    konst.item_range,
                    format!("const `{name}` is not a member of trait `{}`", data.name),
                ),
            }
        }
        // Required items not defined, in the trait's order.
        let mut missing: Vec<(u32, Symbol)> = data
            .functions
            .iter()
            .map(|&f| &items.functions[f])
            .filter(|f| !f.has_body)
            .filter(|f| {
                !imp.functions
                    .iter()
                    .any(|&g| items.functions[g].name == f.name)
            })
            .map(|f| (f.def_range.start(), f.name))
            .collect();
        missing.extend(
            data.types
                .iter()
                .filter(|t| !imp.types.iter().any(|u| u.name == t.name))
                .map(|t| (t.item_range.start(), t.name)),
        );
        missing.extend(
            data.consts
                .iter()
                .map(|&c| &items.consts[c])
                .filter(|c| !c.has_body)
                .filter_map(|c| Some((c.item_range.start(), c.name?)))
                .filter(|&(_, name)| {
                    !imp.consts
                        .iter()
                        .any(|&d| items.consts[d].name == Some(name))
                }),
        );
        missing.sort_by_key(|&(at, _)| at);
        let missing: Vec<String> = missing.iter().map(|(_, n)| format!("`{n}`")).collect();
        if !missing.is_empty() {
            error(
                imp.def_range,
                format!(
                    "not all trait items implemented, missing: {}",
                    missing.join(", ")
                ),
            );
        }
        // The supertraits must hold for the block's type, given its
        // bounds.
        if let (Some(&trait_ref), Some(&self_ty)) = (sigs.impl_traits.get(id), sigs.impls.get(id)) {
            let env = elaborate(sigs, sigs.impl_predicates.get(id).map_or(&[], |p| p));
            let args: Vec<Ty> = std::iter::once(self_ty)
                .chain(trait_ref.args.iter().copied())
                .collect();
            let mut projections = caller_owner_projections(sigs, Some(Owner::Impl(id)));
            projections.extend(caller_supertrait_projections(sigs, &env));
            let parameters =
                flux_solve::unsized_params(items, Some(Owner::Impl(id)), &Generics::default());
            let proof = RigidSolver::new(items, sigs, &env, &projections, &parameters);
            let Some(signature) = sigs.traits.get(t) else {
                continue;
            };
            let goals = signature
                .supertraits
                .iter()
                .map(|sup| sup.with_self(Ty::param(0, kw::SelfUpper)))
                .chain(signature.projected_supertraits.iter().copied());
            for goal in goals {
                // `trait Try: FromResidual<<Self as Try>::Residual>`
                // names the block's own types.
                let goal = goal.subst(&args);
                let goal = Predicate {
                    self_ty: proof.normalize_ty(goal.self_ty, None),
                    trait_ref: TraitRef {
                        args: crate::ty::map_list(goal.trait_ref.args, |t| {
                            proof.normalize_ty(t, None)
                        }),
                        ..goal.trait_ref
                    },
                };
                match proof.evaluate(goal) {
                    Evaluation::Proven => {}
                    Evaluation::Unproven => error(imp.self_range, unmet(items, goal)),
                    Evaluation::Overflow => error(imp.self_range, overflow_message(goal)),
                }
            }
            for projection in &signature.implied {
                if !signature
                    .projected_supertraits
                    .contains(&alias_predicate(projection.alias))
                {
                    continue;
                }
                let projection = projection.subst(&args);
                let alias = projection.alias.map_args(|ty| proof.normalize_ty(ty, None));
                if proof.evaluate(alias_predicate(alias)) != Evaluation::Proven {
                    continue;
                }
                let found = proof.normalize_ty(Ty::alias(alias), None);
                let expected = proof.normalize_rhs(projection);
                if found != expected && found != Ty::ERROR && expected != Ty::ERROR {
                    error(
                        imp.self_range,
                        format!(
                            "type mismatch resolving `{} == {expected}`",
                            Ty::alias(alias)
                        ),
                    );
                }
            }
        }
    }
    deferred
}

/// Detect a family definition returning to an associated name on the same
/// impl header. Ignore changing family arguments, which cannot make such a
/// definition terminate; keep projections on another Self abstract.
fn associated_family_cycle(sigs: &Signatures, imp: ImplId, name: Symbol) -> bool {
    let (Some(&self_ty), Some(&trait_ref)) = (sigs.impls.get(imp), sigs.impl_traits.get(imp))
    else {
        return false;
    };
    let mut pending = vec![name];
    let mut visited = Vec::new();
    while let Some(current) = pending.pop() {
        if visited.contains(&current) {
            continue;
        }
        visited.push(current);
        let Some(rhs) = impl_type(sigs, imp, current) else {
            continue;
        };
        let mut types = vec![rhs];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(ty) = types.pop() {
            if !seen.insert(ty) {
                continue;
            }
            if let TyKind::Alias(alias) = ty.kind()
                && alias.trait_ == trait_ref.trait_
                && alias.args.first() == Some(&self_ty)
                && alias.args.get(1..) == Some(trait_ref.args)
            {
                if alias.name == name {
                    return true;
                }
                pending.push(alias.name);
            }
            types.extend(ty.children());
        }
    }
    false
}

/// Checks that associated type `ty` of trait `impl` block `imp` meets the
/// bounds its trait puts on it.
fn check_type_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    ty: &flux_hir::ImplType,
    error: &mut impl FnMut(TextRange, String),
) {
    let (Some(&trait_ref), Some(&self_ty), Some(t)) = (
        sigs.impl_traits.get(imp),
        sigs.impls.get(imp),
        impl_type(sigs, imp, ty.name),
    ) else {
        return;
    };
    let Some(sig) = sigs.traits.get(trait_ref.trait_) else {
        return;
    };
    let mut args: Vec<Ty> = std::iter::once(self_ty)
        .chain(trait_ref.args.iter().copied())
        .collect();
    let declaration = items.traits[trait_ref.trait_]
        .types
        .iter()
        .find(|required| required.name == ty.name);
    if let Some(declaration) = declaration
        && (declaration.generics.lifetimes.len() != ty.generics.lifetimes.len()
            || declaration.generics.params.len() != ty.generics.params.len()
            || declaration
                .generics
                .params
                .iter()
                .zip(&ty.generics.params)
                .any(|(required, defined)| {
                    crate::param_const_ty(
                        items,
                        items.traits[trait_ref.trait_].loc.module,
                        required,
                    ) != crate::param_const_ty(items, items.impls[imp].module, defined)
                }))
    {
        error(
            ty.ty_range,
            "associated type generic parameters do not match the trait declaration".into(),
        );
        return;
    }
    if (!ty.generics.params.is_empty() || !ty.generics.lifetimes.is_empty())
        && associated_family_cycle(sigs, imp, ty.name)
    {
        error(ty.ty_range, "cycle in associated type family".into());
        return;
    }
    args.extend(crate::params_of(
        &ty.generics,
        items.impls[imp].generics.params.len(),
    ));
    let family = sig
        .families
        .iter()
        .find(|(name, _)| *name == ty.name)
        .map(|(_, family)| family);
    let mut env = sigs
        .impl_predicates
        .get(imp)
        .map_or(Vec::new(), |predicates| predicates.to_vec());
    if let Some(family) = family {
        env.extend(
            family
                .predicates
                .iter()
                .map(|predicate| predicate.subst(&args)),
        );
    }
    let env = elaborate(sigs, &env);
    let own_family = sigs
        .impl_families
        .get(imp)
        .and_then(|families| families.iter().find(|(name, _)| *name == ty.name))
        .map(|(_, family)| family);
    if let Some(family) = family {
        let mut declared_env = sigs
            .impl_predicates
            .get(imp)
            .map_or(Vec::new(), |predicates| predicates.to_vec());
        if let Some(own) = own_family {
            declared_env.extend(own.predicates.iter().copied());
        }
        let declared_env = elaborate(sigs, &declared_env);
        let mut provided = sigs
            .impl_projections
            .get(imp)
            .map_or(Vec::new(), |projections| projections.to_vec());
        if let Some(own) = own_family {
            provided.extend(own.projections.iter().copied());
        }
        let implementation_parameters =
            flux_solve::unsized_params(items, Some(Owner::Impl(imp)), &ty.generics);
        let proof = RigidSolver::new(
            items,
            sigs,
            &declared_env,
            &provided,
            &implementation_parameters,
        );
        for required in &family.predicates {
            let required = normalize_predicate(items, sigs, required.subst(&args));
            if !proof.holds(required, &mut Vec::new()) {
                error(
                    ty.ty_range,
                    "associated type impl does not satisfy its declaration bounds".into(),
                );
                return;
            }
        }
        if let (Some(declaration), Some(sized)) = (declaration, sigs.builtins.sized) {
            for (index, parameter) in declaration.generics.params.iter().enumerate() {
                if !parameter.is_const() && !parameter.maybe_unsized {
                    let goal = Predicate {
                        self_ty: args[1 + trait_ref.args.len() + index],
                        trait_ref: TraitRef {
                            trait_: sized,
                            name: items.traits[sized].name,
                            args: &[],
                        },
                    };
                    if !proof.holds(goal, &mut Vec::new()) {
                        error(
                            ty.ty_range,
                            "associated type impl does not satisfy its declaration bounds".into(),
                        );
                        return;
                    }
                }
            }
        }
        for required in &family.projections {
            let required = required.subst(&args);
            if proof.normalize_ty(Ty::alias(required.alias), None) != proof.normalize_rhs(required)
            {
                error(
                    ty.ty_range,
                    "associated type impl does not satisfy its declaration equalities".into(),
                );
                return;
            }
        }
    }
    let mut projections = sigs
        .impl_projections
        .get(imp)
        .map_or(Vec::new(), |projections| projections.to_vec());
    // The impl's associated definitions are identities in its own generic
    // namespace. Selecting this impl globally can lose parameters determined
    // only by its where-clause outputs.
    for definition in &items.impls[imp].types {
        if definition.generics.params.is_empty()
            && definition.generics.lifetimes.is_empty()
            && let Some(value) = impl_type(sigs, imp, definition.name)
        {
            projections.push(Projection {
                alias: alias_of(items, trait_ref, self_ty, definition.name),
                ty: value,
            });
        }
    }
    if let Some(family) = family {
        projections.extend(
            family
                .projections
                .iter()
                .map(|projection| projection.subst(&args)),
        );
    }
    projections.extend(caller_supertrait_projections(sigs, &env));
    let projections = projections.as_slice();
    let mut declaration_parameters =
        flux_solve::unsized_params(items, Some(Owner::Impl(imp)), &ty.generics);
    if let Some(declaration) = declaration {
        let owner_count = items.impls[imp].generics.params.len();
        for (index, parameter) in declaration.generics.params.iter().enumerate() {
            declaration_parameters[owner_count + index] = parameter.maybe_unsized;
        }
    }
    let declaration_proof =
        RigidSolver::new(items, sigs, &env, projections, &declaration_parameters);
    if let Some(sized) = sigs.builtins.sized {
        for (index, parameter) in ty.generics.params.iter().enumerate() {
            if !parameter.is_const() && !parameter.maybe_unsized {
                let goal = Predicate {
                    self_ty: args[1 + trait_ref.args.len() + index],
                    trait_ref: TraitRef {
                        trait_: sized,
                        name: items.traits[sized].name,
                        args: &[],
                    },
                };
                if !declaration_proof.holds(goal, &mut Vec::new()) {
                    error(
                        ty.ty_range,
                        "associated type impl has stricter bounds than its trait".into(),
                    );
                    return;
                }
            }
        }
    }
    if let Some(own) = sigs
        .impl_families
        .get(imp)
        .and_then(|families| families.iter().find(|(name, _)| *name == ty.name))
        .map(|(_, family)| family)
    {
        for &predicate in &own.predicates {
            let predicate = normalize_predicate(items, sigs, predicate);
            if !declaration_proof.holds(predicate, &mut Vec::new()) {
                error(
                    ty.ty_range,
                    "associated type impl has stricter bounds than its trait".into(),
                );
                return;
            }
        }
        for &projection in &own.projections {
            if normalize(items, sigs, projections, Ty::alias(projection.alias))
                != normalize(items, sigs, projections, projection.ty)
            {
                error(
                    ty.ty_range,
                    "associated type impl has stricter bounds than its trait".into(),
                );
                return;
            }
        }
    }
    let normalized = |ty| declaration_proof.normalize_ty(ty, None);
    let t = normalized(t);
    let parameters = flux_solve::unsized_params(items, Some(Owner::Impl(imp)), &ty.generics);
    if declaration.is_some_and(|declaration| !declaration.maybe_unsized)
        && flux_solve::maybe_unsized(items, sigs, t, &parameters, &env)
    {
        error(ty.ty_range, "associated type output must be sized".into());
        return;
    }

    for &(name, bound) in sig.type_bounds.iter() {
        if name != ty.name {
            continue;
        }
        let goal = bound.subst(&args).with_self(t);
        let goal = Predicate {
            self_ty: goal.self_ty,
            trait_ref: TraitRef {
                args: crate::ty::map_list(goal.trait_ref.args, &normalized),
                ..goal.trait_ref
            },
        };
        if !declaration_proof.holds(goal, &mut Vec::new()) {
            error(ty.ty_range, unmet(items, goal));
            return;
        }
    }
    // `type Out: Add<Output = i32>;`: the type's `Output` must be `i32`.
    let self_param = Ty::param(0, flux_intern::kw::SelfUpper);
    for q in sig.implied.iter() {
        let TyKind::Alias(of) = q.alias.args[0].kind() else {
            continue;
        };
        if of.trait_ != trait_ref.trait_ || of.name != ty.name || of.args[0] != self_param {
            continue;
        }
        let q = q.subst(&args);
        let alias = q.alias.map_args(&normalized);
        let found = normalized(Ty::alias(alias));
        let expected = normalized(q.ty);
        if found != expected && found != Ty::ERROR && expected != Ty::ERROR {
            error(
                ty.ty_range,
                format!(
                    "type mismatch resolving `{} == {expected}`",
                    Ty::alias(alias)
                ),
            );
        }
    }
}

/// Checks method `f` of trait `impl` block `imp` against the trait's
/// method `required`, of which it is the definition.
fn check_method(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    f: FunctionId,
    required: FunctionId,
    error: &mut impl FnMut(TextRange, String),
    deferred: &mut Vec<(FunctionId, DeferredAutoTrait)>,
) {
    let (function, decl) = (&items.functions[f], &items.functions[required]);
    let name = function.name;
    let Some(t) = items.impls[imp].trait_ else {
        return;
    };
    let trait_name = items.traits[t].name;
    // In particular, an unsafe baseline target-feature method cannot satisfy
    // a safe trait declaration: calls through the trait must preserve safety.
    if function.is_unsafe != decl.is_unsafe || function.abi != decl.abi {
        return error(
            function.def_range,
            format!("method `{name}` has an incompatible type for trait"),
        );
    }
    match (function.has_self, decl.has_self) {
        (true, false) => {
            return error(
                function.def_range,
                format!(
                    "method `{name}` has a `{}` declaration in the impl, but not in the trait",
                    self_text(&function.params[0].ty)
                ),
            );
        }
        (false, true) => {
            return error(
                function.def_range,
                format!(
                    "method `{name}` has a `{}` declaration in the trait, but not in the impl",
                    self_text(&decl.params[0].ty)
                ),
            );
        }
        _ => {}
    }
    if function.params.len() != decl.params.len() {
        let range = match (function.params.first(), function.params.last()) {
            (Some(first), Some(last)) => TextRange::new(first.whole.start(), last.whole.end()),
            _ => TextRange::empty(function.param_list.start() + 1),
        };
        let (got, want) = (function.params.len(), decl.params.len());
        return error(
            range,
            format!(
                "method `{name}` has {got} parameter{} but the declaration in trait `{trait_name}::{name}` has {want}",
                if got == 1 { "" } else { "s" }
            ),
        );
    }
    let (got, want) = (function.generics.len(), decl.generics.len());
    if got != want {
        let range = match (
            function.generics.params.first(),
            function.generics.params.last(),
        ) {
            (Some(first), Some(last)) => TextRange::new(first.range.start(), last.range.end()),
            _ => TextRange::empty(function.name_range.end()),
        };
        let params = |n: usize| format!("{n} type parameter{}", if n == 1 { "" } else { "s" });
        return error(
            range,
            format!(
                "method `{name}` has {} but its trait declaration has {}",
                params(got),
                params(want)
            ),
        );
    }
    let kind = |function: &flux_hir::Function, param: &flux_hir::GenericParam| {
        crate::param_const_ty(items, function.loc.module, param)
    };
    let kinds = function.generics.params.iter().zip(&decl.generics.params);
    for (param, required) in kinds {
        if kind(function, param) != kind(decl, required) {
            return error(
                param.range,
                format!(
                    "method `{name}` has an incompatible generic parameter for trait `{trait_name}`"
                ),
            );
        }
    }
    let (Some(&self_ty), Some(trait_ref)) = (sigs.impls.get(imp), sigs.impl_traits.get(imp)) else {
        return;
    };
    // Without all of the trait's types (reported), its signatures cannot
    // be compared.
    let defined = |name| items.impls[imp].types.iter().any(|ty| ty.name == name);
    if !items.traits[t].types.iter().all(|ty| defined(ty.name)) {
        return;
    }
    // The trait's signature for this block: its `Self` and parameters
    // replaced by the block's, and the method's own by this method's.
    let first = items.impls[imp].generics.len();
    let mut args = vec![self_ty];
    args.extend_from_slice(trait_ref.args);
    args.extend(crate::params_of(&function.generics, first));
    // The block's bounds' associated types, and its own: `Self::IntoIter`
    // in `impl<I: Iterator> IntoIterator for I` is `I`.
    let mut projections = sigs
        .impl_projections
        .get(imp)
        .map_or(Vec::new(), |p| p.to_vec());
    extend_impl_associated_equalities(items, sigs, imp, &mut projections);
    projections.extend(
        sigs.fn_projections
            .get(required)
            .into_iter()
            .flatten()
            .map(|projection| projection.subst(&args)),
    );
    // Only the impl's bounds and the trait method's declared bounds are
    // assumptions here. An impl method cannot justify its signature with
    // extra requirements of its own.
    let mut signature_env = sigs
        .impl_predicates
        .get(imp)
        .map_or(Vec::new(), |p| p.to_vec());
    signature_env.extend(
        sigs.fn_predicates
            .get(required)
            .into_iter()
            .flatten()
            .map(|p| p.subst(&args)),
    );
    let signature_env = elaborate(sigs, &signature_env);
    projections.extend(implied_projections(sigs, &signature_env));
    let projections = &projections[..];
    let parameters = flux_solve::unsized_params(items, Some(Owner::Impl(imp)), &decl.generics);
    let method_memberships = sigs
        .fn_predicates
        .get(required)
        .into_iter()
        .flatten()
        .map(|p| p.subst(&args))
        .collect::<Vec<_>>();
    let mut method_memberships = elaborate(sigs, &method_memberships);
    // A method bound can name a subtrait of the trait being implemented.
    // Its supertrait membership does not hide this impl's own type families.
    let implemented = trait_ref.with_self(self_ty);
    method_memberships.retain(|&predicate| predicate != implemented);
    let proof = RigidSolver::new(items, sigs, &signature_env, projections, &parameters)
        .with_abstract_outputs(&method_memberships);
    // Keep caller-owned outputs abstract while resolving impl outputs with
    // independent evidence, using the same context on both sides.
    let normalize_signature = |ty| proof.normalize_ty(ty, None);
    let norm = |sig: &crate::FnSig| crate::FnSig {
        params: sig
            .params
            .iter()
            .copied()
            .map(normalize_signature)
            .collect(),
        ret: normalize_signature(sig.ret),
    };
    let declared_return = sigs[required].ret.subst(&args);
    let mut opaque_outputs = Vec::new();
    declared_return.map_opaques(&mut |opaque| {
        if let Some(output) =
            flux_solve::traits::opaque_return_type(declared_return, sigs[f].ret, opaque.index)
        {
            opaque_outputs.push((opaque, output));
        }
        Ty::opaque(opaque)
    });
    let replace_output = |ty: Ty| {
        ty.map_opaques(&mut |opaque| {
            opaque_outputs
                .iter()
                .find(|(found, _)| *found == opaque)
                .map_or(Ty::opaque(opaque), |(_, output)| *output)
        })
    };
    let mut expected = norm(&sigs[required].subst(&args));
    expected.ret = normalize_signature(replace_output(declared_return));
    let (sig, expected) = (&norm(&sigs[f]), expected);
    let types = sig.params.iter().zip(&expected.params);
    let ranges = function.params.iter().map(|p| p.range);
    let ret_range =
        if function.ret == flux_hir::TypeRef::unit() && function.ret_range == function.name_range {
            TextRange::empty(function.param_list.end())
        } else {
            function.ret_range
        };
    let mismatch = types
        .zip(ranges)
        .chain([((&sig.ret, &expected.ret), ret_range)])
        .find(|((got, want), _)| {
            // Associated type substitution can leave equivalent callable
            // binders represented by different region tables.
            !flux_solve::fn_regions::same_mir_shape(items, **got, **want)
                && **got != Ty::ERROR
                && **want != Ty::ERROR
        });
    if let Some((_, range)) = mismatch {
        error(
            range,
            format!("method `{name}` has an incompatible type for trait"),
        );
    }
    // Its bounds may not ask more than the trait's do (E0276).
    let own = sigs.fn_predicates.get(f).map_or(&[][..], |p| p);
    if own.len() != function.generics.predicates.len() {
        return;
    }
    let mut env: Vec<Predicate> = sigs
        .impl_predicates
        .get(imp)
        .map_or(&[][..], |p| p)
        .to_vec();
    // Both sides with the block's associated types normalized, as the
    // signatures are: the trait's `F: FnMut(B, Self::Item)` is the
    // block's `F: FnMut(B, I::Item)`.
    let norm_predicate = |p: Predicate| {
        let args = crate::ty::map_list(p.trait_ref.args, normalize_signature);
        Predicate {
            self_ty: normalize_signature(p.self_ty),
            trait_ref: TraitRef {
                args,
                ..p.trait_ref
            },
        }
    };
    let declared = sigs.fn_predicates.get(required).map_or(&[][..], |p| p);
    env.extend(declared.iter().map(|p| norm_predicate(p.subst(&args))));
    let env = elaborate(sigs, &env);
    let bound_proof = RigidSolver::new(items, sigs, &env, projections, &parameters);
    // A method's trait memberships can match while its output equalities
    // impose additional requirements on callers.
    for &projection in sigs.fn_projections.get(f).into_iter().flatten() {
        let actual = bound_proof.normalize_ty(Ty::alias(projection.alias), None);
        let expected = bound_proof.normalize_rhs(projection);
        if !actual.has_error()
            && !expected.has_error()
            && !flux_solve::fn_regions::same_mir_shape(items, actual, expected)
        {
            error(
                function.def_range,
                "impl has stricter requirements than trait".to_owned(),
            );
        }
    }
    for p in implicit_sized_predicates(items, sigs, &function.generics, first) {
        if !bound_proof.holds(p, &mut Vec::new()) {
            let index = match p.self_ty.kind() {
                TyKind::Param(p) => p.index as usize - first,
                _ => unreachable!("implicit Sized predicates have parameter receivers"),
            };
            error(
                function.generics.params[index].range,
                "impl has stricter requirements than trait".to_owned(),
            );
        }
    }
    // A trait's opaque result is an output family. Its implementation may
    // refine the concrete type, but must retain every promised bound and
    // associated output equality.
    for &(opaque, output) in &opaque_outputs {
        let replace = |ty: Ty| {
            ty.map_opaques(&mut |found| {
                if found == opaque {
                    output
                } else {
                    replace_output(Ty::opaque(found))
                }
            })
        };
        let bounds: Vec<_> = flux_solve::traits::opaque_bounds(sigs, opaque)
            .into_iter()
            .map(|bound| {
                norm_predicate(Predicate {
                    self_ty: replace(bound.self_ty),
                    trait_ref: crate::TraitRef {
                        args: crate::ty::map_list(bound.trait_ref.args, replace),
                        ..bound.trait_ref
                    },
                })
            })
            .collect();
        let mut output_env = env.clone();
        if function.has_body
            && function.is_async
            && matches!(output.kind(), TyKind::Opaque(actual) if actual.function == f)
        {
            // An async return can supply Send or Sync only after checking its
            // suspension storage. These required bounds can be used to select
            // a blanket impl's associated output while that check is pending.
            for &bound in &bounds {
                if bound.self_ty == output
                    && items.traits[bound.trait_ref.trait_]
                        .lang
                        .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
                    && !output_env.contains(&bound)
                {
                    deferred.push((
                        f,
                        DeferredAutoTrait {
                            predicate: bound,
                            root: None,
                            range: ret_range,
                            caller_bounds: env.clone().into_boxed_slice(),
                            caller_projections: projections.into(),
                            unsized_params: parameters.clone().into_boxed_slice(),
                        },
                    ));
                    output_env.push(bound);
                }
            }
        }
        let output_proof = RigidSolver::new(items, sigs, &output_env, projections, &parameters);
        for bound in bounds {
            let bound = Predicate {
                self_ty: output_proof.normalize_ty(bound.self_ty, None),
                trait_ref: crate::TraitRef {
                    args: crate::ty::map_list(bound.trait_ref.args, |ty| {
                        output_proof.normalize_ty(ty, None)
                    }),
                    ..bound.trait_ref
                },
            };
            if output_proof.holds(bound, &mut Vec::new()) {
                continue;
            }
            // An impl's written opaque bounds can omit Send or Sync when
            // the hidden return type proves it. Async storage is checked
            // after inference, once MIR can determine what survives awaits.
            if function.has_body
                && matches!(output.kind(), TyKind::Opaque(actual) if actual.function == f)
                && flux_solve::traits::elaborate(sigs, &[bound])
                    .iter()
                    .any(|required| {
                        required.self_ty == output
                            && items.traits[required.trait_ref.trait_]
                                .lang
                                .is_some_and(|lang| matches!(lang.as_str(), "send" | "sync"))
                    })
            {
                deferred.push((
                    f,
                    DeferredAutoTrait {
                        predicate: bound,
                        root: None,
                        range: ret_range,
                        caller_bounds: env.clone().into_boxed_slice(),
                        caller_projections: projections.into(),
                        unsized_params: parameters.clone().into_boxed_slice(),
                    },
                ));
                continue;
            }
            error(
                ret_range,
                "return type does not satisfy trait method bounds".to_owned(),
            );
        }
        for projection in flux_solve::traits::opaque_projections(sigs, opaque) {
            let actual =
                output_proof.normalize_ty(Ty::alias(projection.alias.map_args(replace)), None);
            let expected = output_proof.normalize_ty(replace(projection.ty), None);
            if !flux_solve::fn_regions::same_shape(actual, expected) {
                error(
                    ret_range,
                    "return type has an incompatible associated type for trait method".to_owned(),
                );
            }
        }
    }
    for (written, &p) in function.generics.predicates.iter().zip(own) {
        if !bound_proof.holds(norm_predicate(p), &mut Vec::new()) {
            error(
                written.bound.range,
                "impl has stricter requirements than trait".to_owned(),
            );
        }
    }
}

/// The non-family associated types defined by this impl, in its own scope.
pub(super) fn extend_impl_associated_equalities(
    items: &ItemTree,
    sigs: &Signatures,
    imp: ImplId,
    projections: &mut Vec<Projection>,
) {
    let Some(&trait_ref) = sigs.impl_traits.get(imp) else {
        return;
    };
    let self_ty = sigs.impls[imp];
    for &(name, ty) in sigs.impl_types.get(imp).into_iter().flatten() {
        if items.impls[imp]
            .types
            .iter()
            .find(|definition| definition.name == name)
            .is_some_and(|definition| {
                !definition.generics.params.is_empty() || !definition.generics.lifetimes.is_empty()
            })
        {
            continue;
        }
        projections.push(Projection {
            alias: alias_of(items, trait_ref, self_ty, name),
            ty,
        });
    }
}

/// `self`, `&self` or `&mut self`, for a `self` parameter of type `ty`.
fn self_text(ty: &flux_hir::TypeRef) -> &'static str {
    match ty {
        flux_hir::TypeRef::Ref { mutable: true, .. } => "&mut self",
        flux_hir::TypeRef::Ref { .. } => "&self",
        _ => "self",
    }
}

/// Reports `Copy` impls for structs with a field that is not `Copy`
/// (E0204); whether there are any.
fn check_copy_impls(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    checked: u32,
) -> bool {
    let Some(&copy) = items.lang_traits.get(&flux_intern::sym::copy) else {
        return false;
    };
    let mut any = false;
    for &id in items.trait_impls.get(&copy).into_iter().flatten() {
        let imp = &items.impls[id];
        if id.index() < checked as usize {
            continue;
        }
        let Some(&self_ty) = sigs.impls.get(id) else {
            continue;
        };
        let env = elaborate(sigs, sigs.impl_predicates.get(id).map_or(&[], |p| p));
        let projections = sigs.impl_projections.get(id).map_or(&[][..], |p| p);
        if let TyKind::Adt(adt, args) = self_ty.kind()
            && sigs.structs[adt.strukt].iter().any(|field| {
                let field = flux_solve::traits::normalize_with_memberships(
                    items,
                    sigs,
                    projections,
                    &env,
                    field.subst(args),
                );
                !is_copy(items, sigs, &env, field)
            })
        {
            diagnostics.push(Diagnostic {
                file: imp.file,
                range: imp.self_range,
                message: "the trait `Copy` cannot be implemented for this type".into(),
            });
            any = true;
        } else if let TyKind::Adt(adt, _) = self_ty.kind()
            && drop_impl(items, sigs, adt.strukt).is_some()
        {
            diagnostics.push(Diagnostic {
                file: imp.file,
                range: imp.self_range,
                message: "the trait `Copy` cannot be implemented for this type; the type has a destructor".into(),
            });
            any = true;
        }
    }
    any
}

/// Reports `Drop` impls for anything but a struct (E0120), for a struct
/// with arguments other than distinct type parameters (E0366), or with
/// bounds the struct does not have (E0367): a value is dropped the same
/// way whatever its type's arguments are.
/// rustc's E0367 for the lifetime bounds of `Drop` impl `imp` (`'b: 'a`,
/// `T: 'a`) that its struct, with lifetimes `theirs`, does not have or
/// imply; the impl's header is the struct's parameters, `args` its type
/// arguments.
fn drop_lifetime_bounds(
    imp: &flux_hir::Impl,
    regions: &ImplRegions,
    theirs: &StructRegions,
    args: &[Ty],
    error: &mut dyn FnMut(TextRange, &str),
) {
    // The impl's lifetime written as `l`, as the struct's.
    let lifetime = |l: flux_hir::LifetimeRef| -> Option<Region> {
        if l.is_static() {
            return Some(Region::Static);
        }
        let i = regions.names.iter().position(|n| n.name == Some(l.name))?;
        let k = regions
            .self_ty
            .iter()
            .position(|&r| r == Region::Param(i as u32))?;
        Some(Region::Param(k as u32))
    };
    // `a: b` among the struct's lifetimes, as its bounds and fields say.
    let known = |a: Region, b: Region| {
        let mut reached = vec![a];
        let mut i = 0;
        while let Some(&r) = reached.get(i) {
            i += 1;
            if r == b || r == Region::Static {
                return true;
            }
            for p in theirs.outlives.iter() {
                if let Outlives::Region(x, y) = *p
                    && x == r
                    && !reached.contains(&y)
                {
                    reached.push(y);
                }
            }
        }
        false
    };
    // rustc's span for a lifetime's bound is the header with its `where`
    // clause.
    let g = &imp.generics;
    let end = g
        .outlives
        .iter()
        .map(|p| p.shorter.range.end())
        .chain(g.type_outlives.iter().map(|p| p.lifetime.range.end()))
        .chain(g.predicates.iter().map(|p| p.bound.range.end()))
        .fold(imp.def_range.end(), |a, b| a.max(b));
    let whole = TextRange::new(imp.def_range.start(), end);
    for p in g.outlives.iter() {
        let (Some(a), Some(b)) = (lifetime(p.longer), lifetime(p.shorter)) else {
            continue;
        };
        if !known(a, b) {
            let message = format!(
                "`Drop` impl requires `{}: {}` but the struct it is implemented for does not",
                p.longer.name, p.shorter.name
            );
            error(whole, &message);
        }
    }
    for p in g.type_outlives.iter() {
        let TypeRef::Path(path) = &p.ty else { continue };
        let Some(name) = path.as_name() else { continue };
        let Some(j) = g.params.iter().position(|q| q.name == name) else {
            continue;
        };
        // The struct's parameter that the impl's `j` is.
        let is_param =
            |t: Ty, i: usize| matches!(t.kind(), TyKind::Param(q) if q.index as usize == i);
        let Some(k) = args.iter().position(|&a| is_param(a, j)) else {
            continue;
        };
        let Some(b) = lifetime(p.lifetime) else {
            continue;
        };
        let holds = theirs.outlives.iter().any(|q| match *q {
            Outlives::Type(t, c) => is_param(t, k) && known(c, b),
            Outlives::Region(..) => false,
        });
        if !holds {
            let message = format!(
                "`Drop` impl requires `{name}: {}` but the struct it is implemented for does not",
                p.lifetime.name
            );
            error(p.lifetime.range, &message);
        }
    }
}

fn check_drop_impls(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    checked: u32,
) {
    let Some(&drop) = items.lang_traits.get(&flux_intern::sym::drop) else {
        return;
    };
    for &id in items.trait_impls.get(&drop).into_iter().flatten() {
        let imp = &items.impls[id];
        if id.index() < checked as usize {
            continue;
        }
        let Some(&self_ty) = sigs.impls.get(id) else {
            continue;
        };
        let mut error = |range, message: &str| {
            diagnostics.push(Diagnostic {
                file: imp.file,
                range,
                message: message.into(),
            });
        };
        let TyKind::Adt(adt, args) = self_ty.kind() else {
            if self_ty != Ty::ERROR {
                error(
                    imp.self_range,
                    "the `Drop` trait may only be implemented for local structs, enums, and unions",
                );
            }
            continue;
        };
        let mut seen = Vec::new();
        let specialized = args.iter().any(|&a| match a.kind() {
            TyKind::Param(param) if !seen.contains(&param.index) => {
                seen.push(param.index);
                false
            }
            _ => true,
        });
        // Its lifetime arguments too: distinct parameters, not `'static`.
        let regions = sigs.regions.impls.get(id);
        let header = regions.map_or(&[][..], |r| &r.self_ty);
        let mut seen = Vec::new();
        let specialized = specialized
            || header.iter().any(|r| match r {
                Region::Param(i) if !seen.contains(i) => {
                    seen.push(*i);
                    false
                }
                Region::Erased => false,
                _ => true,
            });
        if specialized {
            error(imp.def_range, "`Drop` impls cannot be specialized");
            continue;
        }
        if let (Some(regions), Some(theirs)) = (regions, sigs.regions.structs.get(adt.strukt)) {
            drop_lifetime_bounds(imp, regions, theirs, args, &mut error);
        }
        // Each bound must be one of the struct's, or follow from them.
        let struct_env = elaborate(
            sigs,
            sigs.struct_predicates
                .get(adt.strukt)
                .map_or(&[][..], |p| p),
        );
        // The impl's parameters as the struct's: `args[i]` is the impl's
        // parameter for the struct's `i`th.
        let mut to_struct = vec![Ty::ERROR; imp.generics.len()];
        let names = &items.structs[adt.strukt].generics.params;
        for (i, &a) in args.iter().enumerate() {
            if let TyKind::Param(param) = a.kind() {
                to_struct[param.index as usize] = Ty::param(i as u32, names[i].name);
            }
        }
        let struct_unsized =
            flux_solve::unsized_params(items, None, &items.structs[adt.strukt].generics);
        let struct_projections = sigs
            .struct_projections
            .get(adt.strukt)
            .map_or(&[][..], |p| &**p);
        let proof = RigidSolver::new(
            items,
            sigs,
            &struct_env,
            struct_projections,
            &struct_unsized,
        );
        for p in implicit_sized_predicates(items, sigs, &imp.generics, 0) {
            if !proof.holds(p.subst(&to_struct), &mut Vec::new()) {
                error(
                    imp.def_range,
                    &format!(
                        "`Drop` impl requires `{}: Sized` but the struct it is implemented for does not",
                        p.self_ty
                    ),
                );
            }
        }
        let predicates = sigs.impl_predicates.get(id).map_or(&[][..], |p| p);
        if predicates.len() == imp.generics.predicates.len() {
            for (written, &p) in imp.generics.predicates.iter().zip(predicates) {
                // Bounds that hold anyway: `T: Sized`, `i32: Copy`.
                let has_params =
                    p.self_ty.has_params() || p.trait_ref.args.iter().any(|a| a.has_params());
                if !has_params && proof.holds(p, &mut Vec::new())
                    || has_params && proof.holds(p.subst(&to_struct), &mut Vec::new())
                {
                    continue;
                }
                let p = format!("{}: {}", p.self_ty, written_trait_ref(sigs, p));
                error(
                    written.bound.range,
                    &format!(
                        "`Drop` impl requires `{p}` but the struct it is implemented for does not"
                    ),
                );
            }
            // So must what they say associated types are.
            let declared = sigs.impl_projections.get(id).map_or(&[][..], |p| p);
            let mut theirs = sigs
                .struct_projections
                .get(adt.strukt)
                .map_or(Vec::new(), |p| p.to_vec());
            theirs.extend(implied_projections(sigs, &struct_env));
            for (written, p) in imp.generics.predicates.iter().zip(predicates) {
                let bindings = written.bound.path.args.last().into_iter().flatten();
                for b in bindings.flat_map(|a| a.bindings.iter()) {
                    let q = declared.iter().find(|q| {
                        q.alias.name == b.name
                            && q.alias.trait_ == p.trait_ref.trait_
                            && q.alias.args[0] == p.self_ty
                    });
                    let Some(&q) = q else {
                        continue;
                    };
                    if theirs.contains(&q.subst(&to_struct)) {
                        continue;
                    }
                    error(
                        b.range(),
                        &format!(
                            "`Drop` impl requires `{} == {}` but the struct it is implemented for does not",
                            Ty::alias(q.alias),
                            q.ty
                        ),
                    );
                }
            }
        }
    }
}
