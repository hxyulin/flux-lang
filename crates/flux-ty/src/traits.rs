//! Traits outside of bodies: the bounds of items resolved as predicates,
//! and the checks rustc makes of `impl` blocks, supertraits, overlapping
//! blocks and well-formedness. Whether a predicate holds, and which
//! function a call of a trait's method calls, is `flux_solve::traits`'s.

use flux_hir::{
    Bound, Diagnostic, FileId, FunctionId, Generics, ImplId, ItemCounts, ItemTree, ModuleId, Owner,
    TraitId, TypeRef,
};
use flux_intern::{Symbol, kw};
use flux_syntax::TextRange;
use rustc_hash::FxHashSet;

use crate::regions::{ImplRegions, Outlives, Region, StructRegions};
use crate::ty::{AliasTy, Ty, TyKind};
use crate::{DeferredAutoTrait, Signatures, TypeScope, resolve_type, wrong_arg_count};

use flux_solve::traits::{
    Evaluation, RigidSolver, alias_of, alias_predicate, auto_trait_requirements,
    caller_owner_projections, caller_projections_of, caller_supertrait_projections, drop_impl,
    elaborate, family_requirements, has_error, holds, impl_type, implicit_sized_predicates,
    implied_projections, instantiate_impl_type, is_auto_trait, is_copy, is_rigid, match_impl,
    match_impl_sized, normalize, normalize_predicate, normalize_projection_rhs, owner_param_count,
    owner_predicates, predicates_of, projections_of, select_impl, signature_impl_evidence,
    trait_self_predicate,
};
pub use flux_ty_ir::traits::{
    AssociatedTypeSig, Bounds, Predicate, Projection, TraitDefaults, TraitRef, TraitSig,
};

/// How rustc reports that `p` does not hold: by its trait's
/// `#[diagnostic::on_unimplemented]` message if it has one ("cannot add
/// `i32` to `u8`"), else "the trait bound `S: Tr` is not satisfied".
/// `describe` shows types; `path` is the trait as messages name it.
pub fn unmet_message(
    items: &ItemTree,
    p: Predicate,
    describe: &mut dyn FnMut(Ty) -> String,
    path: &str,
) -> String {
    let data = &items.traits[p.trait_ref.trait_];
    let Some(template) = &data.on_unimplemented else {
        let args: Vec<String> = p.trait_ref.args.iter().map(|&a| describe(a)).collect();
        let args = if args.is_empty() {
            String::new()
        } else {
            format!("<{}>", args.join(", "))
        };
        return format!(
            "the trait bound `{}: {path}{args}` is not satisfied",
            describe(p.self_ty)
        );
    };
    let mut out = String::new();
    let mut rest = &template[..];
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else {
            out.push('{');
            break;
        };
        let name = &rest[..close];
        rest = &rest[close + 1..];
        let param = data
            .generics
            .params
            .iter()
            .position(|g| g.name.as_str() == name);
        match (name, param) {
            ("Self", _) => out.push_str(&describe(p.self_ty)),
            ("This", _) => out.push_str(path),
            (_, Some(i)) if i < p.trait_ref.args.len() => {
                out.push_str(&describe(p.trait_ref.args[i]));
            }
            _ => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
    }
    out.push_str(rest);
    out
}

/// [`unmet_message`] for a check outside a body, which names types
/// and traits as they print.
fn unmet(items: &ItemTree, p: Predicate) -> String {
    if items.traits[p.trait_ref.trait_].lang == Some(flux_intern::sym::sized) {
        return format!(
            "the size for values of type `{}` cannot be known at compilation time",
            p.self_ty
        );
    }
    unmet_message(
        items,
        p,
        &mut |t| t.to_string(),
        items.traits[p.trait_ref.trait_].name.as_str(),
    )
}

/// The trait bound `bound` on `self_ty`, written in `module`: its trait,
/// with the generic arguments written after its last segment, one for
/// each of the trait's parameters, and the associated types it binds.
/// `None` if it did not resolve (reported in `errors`).
pub fn resolve_bound(
    items: &ItemTree,
    module: ModuleId,
    bound: &Bound,
    self_ty: Ty,
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> Option<(TraitRef, Vec<Projection>)> {
    let (t, error) = items.resolve_trait(module, bound);
    if let Some(error) = error {
        errors.push(error);
    }
    trait_ref(items, module, t?, bound, self_ty, scope, errors)
}

/// Trait `t`, named by `bound` for `self_ty`, with the generic arguments
/// written after its last segment, the defaults of those left out, and
/// the associated types it binds.
pub fn trait_ref(
    items: &ItemTree,
    module: ModuleId,
    t: TraitId,
    bound: &Bound,
    self_ty: Ty,
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> Option<(TraitRef, Vec<Projection>)> {
    let scope = TypeScope {
        in_trait_bound: true,
        ..scope
    };
    let data = &items.traits[t];
    let path = &bound.path;
    let last = path.segments.len().saturating_sub(1);
    let at = path.range(last, bound.range);
    let want = data.generics.len();
    let written = path.args(last);
    if written.is_some_and(|args| !args.bounds.is_empty()) {
        errors.push((
            at,
            "associated type bounds in this context are not supported yet".into(),
        ));
        return None;
    }
    // `Fn(A) -> B` is how stable Rust names the `Fn`-family traits, and
    // the only traits it may name so.
    let is_fn = flux_ty_ir::is_call_trait(items, t);
    match written {
        Some(w) if w.parenthesized && !is_fn => {
            errors.push((
                TextRange::new(at.start(), w.range.end()),
                "parenthetical notation is only stable when used with `Fn`-family traits".into(),
            ));
            return None;
        }
        // `core` itself may write them out.
        Some(w) if !w.parenthesized && is_fn && !items.is_core(module) => {
            let range = TextRange::new(at.start(), w.range.end());
            errors.push((
                range,
                "the precise format of `Fn`-family traits' type parameters is subject to change"
                    .into(),
            ));
            return None;
        }
        _ => {}
    }
    let mut args: Vec<Ty> = written.map_or(Vec::new(), |written| {
        crate::resolve_generic_args(
            items,
            module,
            data.loc.module,
            &data.generics.params,
            written,
            scope,
            errors,
        )
    });
    let defaults = scope.defaults.and_then(|d| d.get(t)).map_or(&[][..], |d| d);
    let required = data
        .generics
        .params
        .iter()
        .take_while(|p| p.default.is_none())
        .count();
    if args.len() > want {
        let message = if required < want {
            let n = want;
            format!(
                "trait takes at most {n} generic argument{} but {} generic argument{} {} supplied",
                if n == 1 { "" } else { "s" },
                args.len(),
                if args.len() == 1 { "" } else { "s" },
                if args.len() == 1 { "was" } else { "were" }
            )
        } else {
            wrong_arg_count("trait", want, args.len())
        };
        errors.push((at, message));
        return None;
    }
    if args.len() < required {
        if args.is_empty() {
            errors.push((at, format!("missing generics for trait `{}`", data.name)));
        } else {
            errors.push((at, wrong_arg_count("trait", want, args.len())));
        }
        return None;
    }
    // The defaults of those left out, in terms of `Self` and the ones
    // before.
    while args.len() < want {
        let i = args.len();
        let default = defaults.get(i).copied().flatten().unwrap_or(Ty::ERROR);
        let before: Vec<Ty> = std::iter::once(self_ty)
            .chain(args.iter().copied())
            .collect();
        args.push(default.subst(&before));
    }
    if args.contains(&Ty::ERROR) {
        return None;
    }
    let trait_ref = TraitRef {
        trait_: t,
        name: data.name,
        args: Ty::list(&args),
    };
    let mut projections = Vec::new();
    for binding in written.map_or(&[][..], |w| &w.bindings) {
        // An associated type of a supertrait with the same parameters:
        // `Output` of `FnOnce` in `Fn(A) -> B`, `Item` of `Iterator` in
        // `DoubleEndedIterator<Item = A>`.
        if !data.types.iter().any(|ty| ty.name == binding.name)
            && let Ok(Some(sup_ref)) = supertrait_with_type(items, trait_ref, self_ty, binding.name)
        {
            let ty = resolve_type(items, module, &binding.ty, scope, binding.ty_range, errors);
            if let Some(alias) = resolve_binding_family(
                items,
                module,
                alias_of(items, sup_ref, self_ty, binding.name),
                (binding, ty),
                &bound.bound_lifetimes,
                scope,
                errors,
            ) {
                projections.push(Projection { alias, ty });
            }
            continue;
        }
        if !data.types.iter().any(|ty| ty.name == binding.name) {
            errors.push((
                binding.name_range,
                format!(
                    "associated type `{}` not found for `{}`",
                    binding.name, data.name
                ),
            ));
            continue;
        }
        let ty = resolve_type(items, module, &binding.ty, scope, binding.ty_range, errors);
        if let Some(alias) = resolve_binding_family(
            items,
            module,
            alias_of(items, trait_ref, self_ty, binding.name),
            (binding, ty),
            &bound.bound_lifetimes,
            scope,
            errors,
        ) {
            projections.push(Projection { alias, ty });
        }
    }
    Some((trait_ref, projections))
}

/// Equality binding inputs must be represented independently from their RHS.
/// Owner type-parameter captures are recovered from the caller's generic rows;
/// explicitly written reference/lifetime arguments need occurrence tables.
fn resolve_binding_family(
    items: &ItemTree,
    module: ModuleId,
    alias: AliasTy,
    (binding, result): (&flux_hir::AssocBinding, Ty),
    bound_lifetimes: &[Symbol],
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> Option<AliasTy> {
    let alias = crate::resolve::resolve_family_arguments(
        items,
        module,
        alias,
        binding.args.as_ref(),
        scope,
        binding.range(),
        errors,
        false,
    )?;
    // A quantified equality can describe every invocation of the family.
    // A result that carries regions needs the binder in family argument order.
    fn represented_result(items: &ItemTree, ty: Ty) -> bool {
        !ty.has_aliases()
            || (!matches!(ty.kind(), TyKind::Alias(output)
                if crate::regions::has_projection_inputs(items, output))
                && ty.children().all(|inner| represented_result(items, inner)))
    }
    let supported_family = alias.family_lifetimes != 0
        && alias.owner_lifetimes == 0
        && (alias.args.len() == 1
            || (bound_lifetimes.is_empty()
                && alias.args[1..].iter().all(|&ty| crate::regions::slots(items, ty) == 0)))
        && alias.family_args.is_empty()
        && represented_result(items, result)
        && binding.args.as_ref().is_some_and(|written| {
            if bound_lifetimes.is_empty() {
                return written
                    .lifetimes
                    .iter()
                    .all(|lifetime| lifetime.name.as_str() != "_");
            }
            if bound_lifetimes.len() != alias.family_lifetimes as usize {
                return false;
            }
            if result.has_params() || crate::regions::slots(items, result) != 0 {
                written
                    .lifetimes
                    .iter()
                    .map(|lifetime| lifetime.name)
                    .eq(bound_lifetimes.iter().copied())
            } else {
                bound_lifetimes.iter().all(|name| {
                    written
                        .lifetimes
                        .iter()
                        .any(|lifetime| lifetime.name == *name)
                })
            }
        })
        && items.traits[alias.trait_].types.iter().any(|family| {
            family.name == alias.name
                && family.generics.predicates.is_empty()
                && (family.generics.outlives.is_empty()
                    || bound_lifetimes.is_empty()
                        && binding.args.as_ref().is_some_and(|args| {
                            family_lifetime_arguments_hold(&family.generics, args, scope)
                        }))
                && (family.generics.type_outlives.is_empty()
                    || scope.in_associated_output_bound
                        && bound_lifetimes.is_empty()
                        && family.generics.type_outlives.iter().all(|bound| {
                            matches!(&bound.ty, TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper))
                                && family.generics.lifetimes.iter().any(|lifetime| lifetime.name == bound.lifetime.name)
                        }))
        });
    if (alias.family_lifetimes != 0 && !supported_family)
        || (!alias.family_args.is_empty() && alias.owner_lifetimes != 0)
        || alias
            .family_args
            .iter()
            .any(|&ty| crate::regions::slots(items, ty) != 0)
    {
        errors.push((
            binding.range(),
            "lifetime-bearing associated family equality arguments are not supported yet".into(),
        ));
        return None;
    }
    Some(alias)
}

fn family_lifetime_arguments_hold(
    family: &Generics,
    args: &flux_hir::GenericArgs,
    scope: TypeScope<'_>,
) -> bool {
    use crate::regions::{Outlives, Region, outlives_known};

    let region = |lifetime: flux_hir::LifetimeRef| {
        if lifetime.is_static() {
            Region::Static
        } else {
            Region::Param(lifetime.name.as_u32())
        }
    };
    let select = |lifetime: flux_hir::LifetimeRef| {
        if lifetime.is_static() {
            return Some(Region::Static);
        }
        let index = family
            .lifetimes
            .iter()
            .position(|slot| slot.name == lifetime.name)?;
        Some(region(*args.lifetimes.get(index)?))
    };
    let known: Vec<_> = scope
        .lifetime_bounds
        .iter()
        .map(|bound| Outlives::Region(region(bound.longer), region(bound.shorter)))
        .collect();
    family.outlives.iter().all(|bound| {
        select(bound.longer)
            .zip(select(bound.shorter))
            .is_some_and(|(a, b)| outlives_known(Outlives::Region(a, b), &known))
    })
}

pub(super) enum SupertraitLookupError {
    Ambiguous,
    Unsupported,
}

/// Find the declaring supertrait while preserving forwarded parameters and
/// explicit `Self` arguments. An inherited binding belongs to that complete
/// trait reference, not a prefix of the child trait's arguments.
pub(super) fn supertrait_with_type(
    items: &ItemTree,
    root: TraitRef,
    self_ty: Ty,
    name: Symbol,
) -> Result<Option<TraitRef>, SupertraitLookupError> {
    fn argument(
        items: &ItemTree,
        written: &TypeRef,
        data: &flux_hir::Trait,
        args: &[Ty],
        self_ty: Ty,
    ) -> Option<Ty> {
        match written {
            TypeRef::Tuple(elements) => {
                let types = elements
                    .iter()
                    .map(|ty| argument(items, ty, data, args, self_ty))
                    .collect::<Option<Vec<_>>>()?;
                Some(Ty::tuple(&types))
            }
            TypeRef::Path(path)
                if path.qself.is_none() && path.args.iter().all(Option::is_none) =>
            {
                if let Some(name) = path.as_name() {
                    if name == kw::SelfUpper {
                        return Some(self_ty);
                    }
                    if let Some(index) = data.generics.params.iter().position(|p| p.name == name) {
                        return args.get(index).copied();
                    }
                }
                match items
                    .resolve(data.loc.module, path, flux_hir::def_map::Ns::Types)
                    .ok()?
                {
                    flux_hir::def_map::Resolved::Primitive(name) => {
                        crate::resolve::primitive(name).ok()
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
    fn can_declare(items: &ItemTree, root: TraitId, name: Symbol) -> bool {
        let mut stack = vec![root];
        let mut seen = Vec::new();
        while let Some(current) = stack.pop() {
            if seen.contains(&current) {
                continue;
            }
            seen.push(current);
            let data = &items.traits[current];
            if data.types.iter().any(|ty| ty.name == name) {
                return true;
            }
            stack.extend(
                data.supertraits
                    .iter()
                    .filter_map(|bound| items.resolve_trait(data.loc.module, bound).0),
            );
        }
        false
    }
    let mut stack = vec![(root, vec![root.trait_])];
    let mut found = None;
    let mut budget = 256;
    while let Some((current, ancestors)) = stack.pop() {
        if budget == 0 {
            return Err(SupertraitLookupError::Unsupported);
        }
        budget -= 1;
        let data = &items.traits[current.trait_];
        for bound in data.supertraits.iter() {
            let (Some(sup), _) = items.resolve_trait(data.loc.module, bound) else {
                continue;
            };
            if ancestors.contains(&sup) {
                continue;
            }
            let last = bound.path.segments.len().saturating_sub(1);
            let written = bound.path.args(last);
            let mut args = Vec::new();
            let supplied = written.map_or(&[][..], |w| &w.types);
            let owner_lifetimes = &items.traits[sup].generics.lifetimes;
            // Inherited bindings currently reuse the child's written owner
            // row. A lifetime-bearing edge must forward that row unchanged.
            let lifetimes_forwarded = owner_lifetimes.is_empty()
                || (owner_lifetimes.len() == data.generics.lifetimes.len()
                    && written.is_some_and(|written| {
                        written.lifetimes.iter().map(|l| l.name).eq(data
                            .generics
                            .lifetimes
                            .iter()
                            .map(|param| param.name))
                    }));
            let mut valid = supplied.len() <= items.traits[sup].generics.len()
                && lifetimes_forwarded
                && bound.bound_lifetimes.is_empty();
            for ty in supplied {
                if let Some(ty) = argument(items, ty, data, current.args, self_ty) {
                    args.push(ty);
                } else {
                    valid = false;
                    break;
                }
            }
            for parameter in items.traits[sup].generics.params.iter().skip(args.len()) {
                // Resolve defaults in the declaring supertrait's scope.
                let Some(ty) = parameter
                    .default
                    .as_ref()
                    .and_then(|(ty, _)| argument(items, ty, &items.traits[sup], &args, self_ty))
                else {
                    valid = false;
                    break;
                };
                args.push(ty);
            }
            if !valid {
                // An unrepresented edge may compete with an otherwise supported
                // declaration. Never select the first representable spelling.
                if can_declare(items, sup, name) {
                    return Err(SupertraitLookupError::Unsupported);
                }
                continue;
            }
            let next = TraitRef {
                trait_: sup,
                name: items.traits[sup].name,
                args: Ty::list(&args),
            };
            if items.traits[sup].types.iter().any(|ty| ty.name == name) {
                if found.is_some_and(|previous| previous != next) {
                    return Err(SupertraitLookupError::Ambiguous);
                }
                found = Some(next);
            } else {
                let mut ancestors = ancestors.clone();
                ancestors.push(sup);
                stack.push((next, ancestors));
            }
        }
    }
    Ok(found)
}

/// The bounds of `generics`, in its list and `where` clause, written in
/// `module`; those that did not resolve are left out (reported in
/// `errors`).
pub fn resolve_predicates(
    items: &ItemTree,
    module: ModuleId,
    generics: &Generics,
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> Bounds {
    let scope = TypeScope {
        lifetime_bounds: &generics.outlives,
        ..scope
    };
    let mut out = Bounds::default();
    for p in generics.predicates.iter() {
        let self_ty = resolve_type(items, module, &p.ty, scope, p.ty_range, errors);
        let Some((trait_ref, projections)) =
            resolve_bound(items, module, &p.bound, self_ty, scope, errors)
        else {
            continue;
        };
        if self_ty != Ty::ERROR {
            out.predicates.push(trait_ref.with_self(self_ty));
            out.projections.extend(projections);
        }
    }
    out
}

/// A written bound must satisfy its supertrait equalities even when its
/// methods are unused. Direct contradictory where equalities alone can be
/// unused assumptions in Rust; they are checked when selecting that proof.
fn check_caller_supertraits(
    items: &ItemTree,
    sigs: &Signatures,
    scope: (&[Predicate], &[bool]),
    mut caller: Vec<Projection>,
    file: FileId,
    range: TextRange,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let (predicates, unsized_params) = scope;
    let env = elaborate(sigs, predicates);
    let required = caller_supertrait_projections(sigs, &env);
    if required.is_empty() {
        return;
    }
    caller.extend(required.iter().copied());
    // Equality of proof keys includes projections in Self and trait args,
    // but never normalizes the associated projection being constrained.
    let key = |alias: AliasTy| alias.map_args(|ty| normalize(items, sigs, &caller, ty));
    for q in required {
        let q_key = key(q.alias);
        // Moving a required equality to another receiver needs RHS evidence
        // there. Membership alone carries no associated-type constraint;
        // the equality on the original receiver must not certify that move.
        // Keep the guarded comparison when that proof context is absent.
        let receiver_proven = q_key.args[0] == q.alias.args[0]
            || caller.iter().any(|p| {
                !p.is_tautology()
                    && p.alias.args[0] == q_key.args[0]
                    && key(p.alias) == q_key
                    && normalize_projection_rhs(items, sigs, &caller, *p)
                        == normalize_projection_rhs(items, sigs, &caller, q)
            })
            || signature_impl_evidence(
                items,
                sigs,
                &env,
                unsized_params,
                &caller,
                Projection {
                    alias: q_key,
                    ty: q.ty,
                },
            );
        if caller.iter().any(|p| {
            // A written tautology cannot contradict a required equality.
            // Still check every required RHS: a recursive supertrait
            // declaration must not certify itself against a real constraint.
            !(receiver_proven && p.is_tautology() && key(p.alias) != p.alias && p.alias != q.alias)
                && key(p.alias) == q_key
                && normalize_projection_rhs(items, sigs, &caller, *p)
                    != normalize_projection_rhs(items, sigs, &caller, q)
        }) {
            diagnostics.push(Diagnostic {
                file,
                range,
                message: format!("type annotations needed: cannot satisfy `{q}`"),
            });
            break;
        }
    }
}

fn orphan_input_head(items: &ItemTree, mut ty: Ty) -> Ty {
    loop {
        ty = match ty.kind() {
            TyKind::Ref(_, inner) => inner,
            TyKind::Adt(adt, [inner, ..])
                if flux_solve::is_lang_struct(items, adt.strukt, "owned_box")
                    || flux_solve::is_lang_struct(items, adt.strukt, "pin") =>
            {
                *inner
            }
            _ => return ty,
        };
    }
}

fn orphan_local_input(items: &ItemTree, own: flux_hir::CrateId, ty: Ty) -> bool {
    match orphan_input_head(items, ty).kind() {
        TyKind::Adt(adt, _) => items.modules[items.structs[adt.strukt].loc.module].krate == own,
        TyKind::Dynamic(d) => items.modules[items.traits[d.trait_].loc.module].krate == own,
        _ => false,
    }
}

fn orphan_input_is_closed(items: &ItemTree, ty: Ty) -> bool {
    !matches!(
        orphan_input_head(items, ty).kind(),
        TyKind::Param(_) | TyKind::Alias(_) | TyKind::Infer(_) | TyKind::Error | TyKind::Opaque(_)
    )
}

fn orphan_predicate_inputs_are_closed(items: &ItemTree, predicate: Predicate) -> bool {
    let params = &items.traits[predicate.trait_ref.trait_].generics.params;
    orphan_input_is_closed(items, predicate.self_ty)
        && predicate
            .trait_ref
            .args
            .iter()
            .enumerate()
            .all(|(index, &ty)| {
                // An unknown const argument cannot confer locality on an impl.
                params.get(index).is_some_and(|param| param.is_const())
                    || orphan_input_is_closed(items, ty)
            })
}

/// Rust's ordered orphan check: a local trait, or a local input type with
/// no uncovered type parameters before it. References, Box and Pin are fundamental
/// wrappers; other foreign constructors cover parameters but do not confer locality.
fn orphan_error(items: &ItemTree, sigs: &Signatures, id: ImplId) -> Option<(TextRange, String)> {
    let imp = &items.impls[id];
    let trait_id = imp.trait_?;
    let own = items.modules[imp.module].krate;
    if items.is_core(imp.module) || items.modules[items.traits[trait_id].loc.module].krate == own {
        return None;
    }
    let self_ty = *sigs.impls.get(id)?;
    let args = sigs.impl_traits.get(id)?.args;
    let projections = sigs.impl_projections.get(id).map_or(&[][..], |p| p);
    let inputs: Vec<_> = std::iter::once(self_ty)
        .chain(args.iter().copied())
        .map(|ty| normalize(items, sigs, projections, ty))
        .collect();
    if inputs.contains(&Ty::ERROR) {
        return None;
    }
    let first = inputs
        .iter()
        .position(|&ty| orphan_local_input(items, own, ty));
    let uncovered = inputs[..first.unwrap_or(inputs.len())]
        .iter()
        .find_map(|&ty| {
            let TyKind::Param(param) = orphan_input_head(items, ty).kind() else {
                return None;
            };
            let mut params = imp.generics.params.iter();
            params.find(|p| p.name == param.name && !p.is_const())
        });
    if let Some(param) = uncovered {
        let name = param.name;
        let message = if first.is_some() {
            format!(
                "type parameter `{name}` must be covered by another type when it appears before the first local type"
            )
        } else {
            format!(
                "type parameter `{name}` must be used as an argument to some local type (e.g., `MyStruct<{name}>`)"
            )
        };
        return Some((param.range, message));
    }
    if first.is_none() {
        let kind = match self_ty.kind() {
            TyKind::Adt(..) => "types defined outside of the crate",
            TyKind::Int(_) | TyKind::Bool | TyKind::Char | TyKind::Str => "primitive types",
            _ => "arbitrary types",
        };
        return Some((
            imp.def_range,
            format!("only traits defined in the current crate can be implemented for {kind}"),
        ));
    }
    None
}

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
fn extend_impl_associated_equalities(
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

/// Normalize a family selected by one local structural impl header. Generic
/// families with abstract inputs, competing headers, or upstream declarations
/// remain opaque; projection inversion never binds an intersection variable.
/// An unresolved projection in another candidate's header can still match.
/// A header whose implicit Sized requirement is impossible cannot compete.
fn unique_coherence_impl(items: &ItemTree, sigs: &Signatures, goal: Predicate) -> Option<ImplId> {
    let goal_header: Vec<Ty> = std::iter::once(goal.self_ty)
        .chain(goal.trait_ref.args.iter().copied())
        .collect();
    let mut candidates = sigs
        .impl_index
        .impls_for(items, goal.trait_ref.trait_, goal.self_ty)
        .filter(|&imp| {
            let Some(trait_ref) = sigs.impl_traits.get(imp) else {
                return true;
            };
            let header: Vec<Ty> = std::iter::once(sigs.impls[imp])
                .chain(trait_ref.args.iter().copied())
                .collect();
            let Some(bindings) = unify_header_types(&header, &goal_header) else {
                return false;
            };
            let mut substitution = HeaderSubstitution::new(&bindings);
            !items.impls[imp]
                .generics
                .params
                .iter()
                .enumerate()
                .any(|(index, param)| {
                    !param.is_const()
                        && !param.maybe_unsized
                        && sigs.is_unsized(substitution.apply(
                            false,
                            Ty::param(index as u32, param.name),
                            0,
                        ))
                })
        });
    candidates.next().filter(|_| candidates.next().is_none())
}

fn coherence_header_ty(items: &ItemTree, sigs: &Signatures, own: flux_hir::CrateId, ty: Ty) -> Ty {
    fn walk(
        items: &ItemTree,
        sigs: &Signatures,
        own: flux_hir::CrateId,
        ty: Ty,
        active: &mut Vec<Ty>,
    ) -> Ty {
        if !ty.has_aliases() || active.len() >= 64 || active.contains(&ty) {
            return ty;
        }
        active.push(ty);
        let nested = ty.map_children(|child| walk(items, sigs, own, child, active));
        let normalized = if !nested.has_params() && !nested.has_infer() && !nested.has_opaques() {
            normalize(items, sigs, &[], nested)
        } else if let TyKind::Alias(alias) = nested.kind()
            && !is_rigid(alias.args[0])
        {
            // A known constructor can choose one family declaration even with
            // rigid generic arguments. Competing headers remain possible under
            // specialization; their bounds are not negative evidence here.
            let goal = alias_predicate(alias);
            if let Some((imp, args)) = select_impl(items, sigs, goal)
                && Some(imp) == unique_coherence_impl(items, sigs, goal)
                && items.modules[items.impls[imp].module].krate == own
                && let Some(rhs) = instantiate_impl_type(sigs, imp, alias, &args)
            {
                walk(items, sigs, own, rhs, active)
            } else {
                nested
            }
        } else {
            nested
        };
        active.pop();
        normalized
    }
    walk(items, sigs, own, ty, &mut Vec::new())
}

/// The output of the only possible impl for a local receiver. This is
/// conditional on the receiver meeting the impl's prerequisites.
fn local_coherence_output(
    items: &ItemTree,
    sigs: &Signatures,
    own: flux_hir::CrateId,
    alias: AliasTy,
    self_ty: Ty,
) -> Option<Ty> {
    if alias.args.len() != 1
        || crate::regions::has_declared_projection_inputs(alias)
        || !matches!(self_ty.kind(), TyKind::Adt(..))
        || !orphan_local_input(items, own, self_ty)
        || self_ty.has_error()
    {
        return None;
    }
    let goal = Predicate {
        self_ty,
        ..alias_predicate(alias)
    };
    let imp = unique_coherence_impl(items, sigs, goal)?;
    let args = match_impl(items, sigs, imp, goal)?;
    instantiate_impl_type(sigs, imp, alias, &args)
}

fn refine_header_intersection(
    items: &ItemTree,
    sigs: &Signatures,
    own: flux_hir::CrateId,
    a: &[Ty],
    b: &[Ty],
    bindings: HeaderBindings,
) -> Option<HeaderBindings> {
    if !a.iter().chain(b).any(|ty| ty.has_aliases()) {
        return Some(bindings);
    }
    let output = |bound: &HeaderBindings, (side, ty): HeaderSide| {
        let TyKind::Alias(alias) = ty.kind() else {
            return None;
        };
        let &[receiver] = alias.args else { return None };
        let (side, self_ty) = resolve_header_binding(bound, (side, receiver));
        if self_ty.has_aliases() {
            return None;
        }
        local_coherence_output(items, sigs, own, alias, self_ty).map(|ty| (side, ty))
    };
    // The first pass can fix a projection's receiver through another header
    // position. Match its now-known output before substituting the bounds.
    unify_header_equations_with(
        a.iter().zip(b).map(|(&a, &b)| ((false, a), (true, b))),
        bindings,
        &output,
    )
}

/// A selection can require a receiver to equal a type containing itself.
/// For example, when an iterator is its own IntoIter, a conversion from any
/// iterable to Wrapper<Iterable::IntoIter> cannot be the identity conversion.
fn intersection_excluded_by_self_projections(
    items: &ItemTree,
    sigs: &Signatures,
    own: flux_hir::CrateId,
    impls: [ImplId; 2],
    headers: [&[Ty]; 2],
    bindings: &HeaderBindings,
) -> bool {
    let receiver = |side, alias: AliasTy| {
        let &[receiver] = alias.args else {
            return None;
        };
        let (_, self_ty) = resolve_header_binding(bindings, (side, receiver));
        (local_coherence_output(items, sigs, own, alias, self_ty)? == self_ty).then_some(receiver)
    };
    fn rewrite(ty: Ty, side: bool, receiver: &impl Fn(bool, AliasTy) -> Option<Ty>) -> Ty {
        if let TyKind::Alias(alias) = ty.kind()
            && let Some(subject) = receiver(side, alias)
        {
            return rewrite(subject, side, receiver);
        }
        if ty.has_aliases() {
            ty.map_children(|ty| rewrite(ty, side, receiver))
        } else {
            ty
        }
    }
    let mut equations = Vec::new();
    for (side, imp) in [(false, impls[0]), (true, impls[1])] {
        for projection in sigs.impl_projections.get(imp).into_iter().flatten() {
            if let Some(subject) = receiver(side, projection.alias) {
                equations.push((
                    (side, subject),
                    (side, rewrite(projection.ty, side, &receiver)),
                ));
            }
        }
    }
    let [a, b] = headers;
    if equations.is_empty() && !a.iter().chain(b).any(|ty| ty.has_aliases()) {
        return false;
    }
    let headers = a.iter().zip(b).map(|(&a, &b)| {
        (
            (false, rewrite(a, false, &receiver)),
            (true, rewrite(b, true, &receiver)),
        )
    });
    unify_header_equations(headers.chain(equations)).is_none()
}

/// A fixed output of the intersection's only possible impl can exclude a
/// different equality. An upstream impl can provide it when the input is
/// orphan-closed and local to the crate checking the overlap.
fn coherence_projection_impossible(
    items: &ItemTree,
    sigs: &Signatures,
    own: flux_hir::CrateId,
    Projection { alias, ty }: Projection,
) -> bool {
    // For a local trait, every impl of a concrete input is visible. Erasing
    // lifetimes can add candidates, but a structural output mismatch in the
    // only remaining candidate still rules out the equality at any lifetime.
    let local = items.modules[items.traits[alias.trait_].loc.module].krate == own;
    let known = |ty: Ty| !ty.has_aliases() && !ty.has_opaques() && !ty.has_error();
    // Unknown variables inside covering constructors cannot provide a
    // downstream orphan anchor. Leave uncovered variables open.
    let local_input = alias
        .args
        .iter()
        .copied()
        .any(|ty| orphan_local_input(items, own, ty))
        && alias.args.iter().copied().all(|ty| {
            known(ty)
                && !matches!(
                    orphan_input_head(items, ty).kind(),
                    TyKind::Param(_) | TyKind::Infer(_)
                )
        });
    let closed = |ty: Ty| {
        !ty.has_infer()
            && if local || local_input {
                !ty.has_params() && known(ty)
            } else {
                crate::regions::is_closed_region_free(items, ty)
            }
    };
    if alias.owner_lifetimes != 0
        || alias.family_lifetimes != 0
        || !alias.family_args.is_empty()
        || !(local_input || alias.args.iter().copied().all(closed))
        || !closed(ty)
    {
        return false;
    }
    let goal = alias_predicate(alias);
    let Some(imp) = unique_coherence_impl(items, sigs, goal) else {
        return false;
    };
    if items.modules[items.impls[imp].module].krate != own && !local_input {
        return false;
    }
    let Some(args) = match_impl(items, sigs, imp, goal) else {
        return false;
    };
    instantiate_impl_type(sigs, imp, alias, &args).is_some_and(|actual| {
        closed(actual)
            && (std::mem::discriminant(&actual.kind()) != std::mem::discriminant(&ty.kind())
                || (crate::regions::is_closed_region_free(items, actual)
                    && crate::regions::is_closed_region_free(items, ty)
                    && unify_headers(&[actual], &[ty]).is_none()))
    })
}

/// Intersected headers retain implicit Sized requirements. A local bound also
/// cannot hold for an orphan-closed constructor without an existing proof:
/// downstream crates cannot add that impl (`&[T]`, for example).
fn intersection_excluded_by_bounds(
    items: &ItemTree,
    sigs: &Signatures,
    a: ImplId,
    b: ImplId,
    bindings: &HeaderBindings,
) -> bool {
    fn resolved(ty: Ty) -> bool {
        !ty.has_params() && !ty.has_infer() && !ty.has_aliases() && !ty.has_opaques()
    }
    let own = items.modules[items.impls[b].module].krate;
    let bounds_of = |id: ImplId| {
        let mut bounds = sigs
            .impl_predicates
            .get(id)
            .map_or(&[][..], |bounds| &**bounds)
            .to_vec();
        // Header matching checks implicit Sized separately. The symmetric
        // intersection must carry the same requirement through substitution.
        bounds.extend(implicit_sized_predicates(
            items,
            sigs,
            &items.impls[id].generics,
            0,
        ));
        (bounds, sigs.impl_projections.get(id).map_or(&[][..], |p| p))
    };
    let a_bounds = bounds_of(a);
    let b_bounds = bounds_of(b);
    let bounds = substitute_impl_bounds(
        bindings,
        (&a_bounds.0, a_bounds.1),
        (&b_bounds.0, b_bounds.1),
    );
    if bounds
        .projections
        .into_iter()
        .any(|projection| coherence_projection_impossible(items, sigs, own, projection))
    {
        return true;
    }
    if bounds.predicates.iter().any(|predicate| {
        if sigs.builtins.sized == Some(predicate.trait_ref.trait_)
            && sigs.is_unsized(predicate.self_ty)
        {
            return true;
        }
        let open_object_bound = match predicate.self_ty.kind() {
            TyKind::Dynamic(object) => {
                flux_solve::objects::supertraits_of(items, object.trait_)
                    .contains(&predicate.trait_ref.trait_)
                    && (!resolved(predicate.self_ty)
                        || !predicate.trait_ref.args.iter().copied().all(resolved))
            }
            _ => false,
        };
        let trait_ = predicate.trait_ref.trait_;
        let data = &items.traits[trait_];
        // With a local nominal self type, an ordinary foreign trait is
        // orphan-closed too. The self constructor stays fixed when its
        // nested associated types are normalized.
        let local_self = data.lang.is_none()
            && !is_auto_trait(items, trait_)
            && matches!(predicate.self_ty.kind(), TyKind::Adt(adt, _)
                if items.modules[items.structs[adt.strukt].loc.module].krate == own);
        (items.modules[data.loc.module].krate == own || local_self)
            && orphan_predicate_inputs_are_closed(items, *predicate)
            && !open_object_bound
            && sigs
                .impl_index
                .impls_for(items, predicate.trait_ref.trait_, predicate.self_ty)
                .next()
                .is_none()
            // Objects and builtin traits can satisfy bounds without an impl
            // block. Absence from the index alone is not a negative proof.
            && !holds(items, sigs, &[], *predicate)
    }) {
        return true;
    }
    bounds
        .predicates
        .into_iter()
        .any(|predicate| coherence_goal_impossible(items, sigs, own, predicate, &mut Vec::new()))
}

/// A negative proof for an orphan-knowable intersection goal. Generic inputs
/// follow blanket prerequisites only while every goal retains orphan-closed
/// inputs. Missing upstream
/// impls, unresolved projections and recursive bounds remain unknown.
fn coherence_goal_impossible(
    items: &ItemTree,
    sigs: &Signatures,
    own: flux_hir::CrateId,
    goal: Predicate,
    active: &mut Vec<Predicate>,
) -> bool {
    fn known_shape(ty: Ty) -> bool {
        !has_error(ty) && !ty.has_opaques() && !matches!(ty.kind(), TyKind::Alias(_))
    }
    if active.len() >= 32 {
        return false;
    }
    let goal = normalize_predicate(items, sigs, goal);
    if goal.self_ty.is_unsized()
        && let Some(sized) = sigs.builtins.sized
        && elaborate(sigs, &[goal])
            .iter()
            .any(|bound| bound.self_ty == goal.self_ty && bound.trait_ref.trait_ == sized)
    {
        // Even the owner of an upstream trait cannot implement its `Sized`
        // contract for a primitive dynamically sized type.
        return true;
    }
    // The private function-pointer marker has compiler-only implementations.
    // A known outer constructor cannot become a function pointer, even when
    // its arguments are still intersection variables or contain error holes.
    if items.traits[goal.trait_ref.trait_]
        .lang
        .is_some_and(|lang| lang.as_str() == "fn_ptr_trait")
        && !is_rigid(goal.self_ty)
        && !matches!(goal.self_ty.kind(), TyKind::FnPtr(_) | TyKind::Error)
    {
        return true;
    }
    if !known_shape(goal.self_ty)
        || !goal.trait_ref.args.iter().copied().all(known_shape)
        || active.contains(&goal)
    {
        return false;
    }
    let trait_module = items.traits[goal.trait_ref.trait_].loc.module;
    // The compiler's core and alloc are distributed together. Their internal
    // coherence checks see the same closed set of library implementations.
    let local_trait = items.modules[trait_module].krate == own
        || (items.crates[own.0 as usize].is_core && items.is_core(trait_module))
        // Fn traits are fundamental: stable coherence can rely on a closed
        // type not implementing them. Bare parameters remain open below.
        || crate::fn_trait_kind(items, goal.trait_ref.trait_).is_some();
    let has_local_input = std::iter::once(goal.self_ty)
        .chain(goal.trait_ref.args.iter().copied())
        .any(|ty| orphan_local_input(items, own, ty));
    if (!local_trait && !has_local_input) || holds(items, sigs, &[], goal) {
        return false;
    }
    let goal_header: Vec<Ty> = std::iter::once(goal.self_ty)
        .chain(goal.trait_ref.args.iter().copied())
        .collect();
    let intersection_impossible = |imp, active: &mut Vec<Predicate>| {
        let (Some(&self_ty), Some(trait_ref)) = (sigs.impls.get(imp), sigs.impl_traits.get(imp))
        else {
            return false;
        };
        let header: Vec<Ty> = std::iter::once(self_ty)
            .chain(trait_ref.args.iter().copied())
            .map(|ty| coherence_header_ty(items, sigs, own, ty))
            .collect();
        let Some(bindings) = unify_header_types(&header, &goal_header) else {
            return true;
        };
        let predicates = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
        let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        let bounds = substitute_impl_bounds(&bindings, (predicates, projections), (&[], &[]));
        // Keep unresolved projections open. A bound that is independently
        // impossible still rules out this wider set of inputs.
        header.iter().all(|&ty| !has_error(ty) && !ty.has_opaques())
            && (bounds
                .predicates
                .into_iter()
                .any(|p| coherence_goal_impossible(items, sigs, own, p, active))
                || bounds
                    .projections
                    .into_iter()
                    .any(|p| coherence_projection_impossible(items, sigs, own, p)))
    };
    if std::iter::once(goal.self_ty)
        .chain(goal.trait_ref.args.iter().copied())
        .any(|ty| ty.has_params() || ty.has_infer() || ty.has_aliases())
    {
        // Ordinary lang-marked traits (Iterator, From, ...) have no extra
        // compiler-provided candidates. Only structural and callable builtin
        // proofs must remain open in addition to the indexed implementations.
        // Nominal Copy/Clone require an indexed impl, including derives.
        let implicit_auto = is_auto_trait(items, goal.trait_ref.trait_)
            && (!matches!(goal.self_ty.kind(), TyKind::Adt(..))
                || auto_trait_requirements(items, sigs, goal).is_some());
        let implicit_trait = implicit_auto
            || items.traits[goal.trait_ref.trait_]
                .lang
                .is_some_and(|lang| {
                    matches!(lang.as_str(), "sized" | "fn_ptr_trait")
                        || (matches!(lang.as_str(), "copy" | "clone")
                            && !matches!(goal.self_ty.kind(), TyKind::Adt(_, _)))
                })
            || (crate::fn_trait_kind(items, goal.trait_ref.trait_).is_some()
                && matches!(
                    goal.self_ty.kind(),
                    TyKind::FnDef(_) | TyKind::FnPtr(_) | TyKind::Closure(_, _)
                ));
        if !orphan_predicate_inputs_are_closed(items, goal)
            || implicit_trait
            || matches!(goal.self_ty.kind(), TyKind::Dynamic(object)
                if flux_solve::objects::supertraits_of(items, object.trait_)
                    .contains(&goal.trait_ref.trait_))
        {
            return false;
        }
        active.push(goal);
        let impossible = sigs
            .impl_index
            .impls_for(items, goal.trait_ref.trait_, goal.self_ty)
            .all(|imp| intersection_impossible(imp, active));
        active.pop();
        return impossible;
    }
    // Builtin structural candidates need their own prerequisites too. A failed
    // positive proof by itself never means that there is no builtin candidate.
    if let Some(requirements) = auto_trait_requirements(items, sigs, goal) {
        active.push(goal);
        let impossible = requirements
            .into_iter()
            .any(|p| coherence_goal_impossible(items, sigs, own, p, active));
        active.pop();
        if !impossible {
            return false;
        }
    }
    active.push(goal);
    let impossible = sigs
        .impl_index
        .impls_for(items, goal.trait_ref.trait_, goal.self_ty)
        .all(|imp| {
            // An indexed impl can lack a resolved trait header after an error.
            // It cannot establish that the goal is impossible.
            let (Some(&self_ty), Some(trait_ref)) =
                (sigs.impls.get(imp), sigs.impl_traits.get(imp))
            else {
                return false;
            };
            let Some(args) = match_impl(items, sigs, imp, goal) else {
                // Another input, such as Self, may still fix the prerequisites
                // of a projected trait argument.
                return (!self_ty.has_aliases()
                    && !trait_ref.args.iter().any(|ty| ty.has_aliases()))
                    || intersection_impossible(imp, active);
            };
            sigs.impl_predicates
                .get(imp)
                .into_iter()
                .flatten()
                .any(|p| coherence_goal_impossible(items, sigs, own, p.subst(&args), active))
                || sigs
                    .impl_projections
                    .get(imp)
                    .into_iter()
                    .flatten()
                    .any(|p| coherence_projection_impossible(items, sigs, own, p.subst(&args)))
        });
    active.pop();
    impossible
}

/// `self`, `&self` or `&mut self`, for a `self` parameter of type `ty`.
fn self_text(ty: &flux_hir::TypeRef) -> &'static str {
    match ty {
        flux_hir::TypeRef::Ref { mutable: true, .. } => "&mut self",
        flux_hir::TypeRef::Ref { .. } => "&self",
        _ => "self",
    }
}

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
        let (env, projections) = scope(owner_predicates(items, sigs, konst.owner), Vec::new());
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

/// Whether the header of `impl` block `imp` names an associated type
/// whose trait holds for no types the block may be for, given its
/// bounds: then it overlaps no other block, as rustc finds.
fn broken_header(items: &ItemTree, sigs: &Signatures, imp: ImplId) -> bool {
    let self_ty = sigs.impls.get(imp).copied().unwrap_or(Ty::ERROR);
    let trait_args = sigs.impl_traits.get(imp).map_or(&[][..], |t| t.args);
    let header = || std::iter::once(self_ty).chain(trait_args.iter().copied());
    if !header().any(|t| t.has_aliases()) {
        return false;
    }
    let own = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
    let env = elaborate(sigs, own);
    let mut aliases = Vec::new();
    header().for_each(|t| collect_aliases(t, &mut aliases));
    aliases.into_iter().any(|alias| {
        let goal = normalize_predicate(items, sigs, alias_predicate(alias));
        if holds(items, sigs, &env, goal) {
            return false;
        }
        let mut impls = sigs
            .impl_index
            .impls_for(items, goal.trait_ref.trait_, goal.self_ty);
        !impls.any(|other| {
            sigs.impls
                .get(other)
                .is_some_and(|&ty| crate::overlap(ty, goal.self_ty))
        })
    })
}

/// Whether `ty` has an associated type whose trait does not hold given
/// `env`.
fn broken_alias(items: &ItemTree, sigs: &Signatures, env: &[Predicate], ty: Ty) -> bool {
    if !ty.has_aliases() {
        return false;
    }
    let mut aliases = Vec::new();
    collect_aliases(ty, &mut aliases);
    aliases.into_iter().any(|alias| {
        let goal = normalize_predicate(items, sigs, alias_predicate(alias));
        !holds(items, sigs, env, goal)
    })
}

/// The associated types in `ty`, those in their arguments first.
fn collect_aliases(ty: Ty, out: &mut Vec<AliasTy>) {
    match ty.kind() {
        TyKind::Alias(alias) => {
            for &a in alias.args.iter().chain(alias.family_args) {
                collect_aliases(a, out);
            }
            out.push(alias);
        }
        TyKind::Adt(_, list) | TyKind::Tuple(list) | TyKind::Closure(_, list) => {
            list.iter().for_each(|&t| collect_aliases(t, out));
        }
        TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Array(t, _) | TyKind::Slice(t) => {
            collect_aliases(t, out)
        }
        TyKind::FnDef(_) | TyKind::FnPtr(_) => {
            ty.children().for_each(|t| collect_aliases(t, out));
        }
        _ => {}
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

fn overflow_message(goal: Predicate) -> String {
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

/// What makes `goal`, which does not hold given `env`, fail: through the
/// one `impl` block whose header matches it, the first of its bounds
/// that fails, as rustc reports; else `goal` itself.
pub fn unmet_leaf(
    items: &ItemTree,
    sigs: &Signatures,
    env: &[Predicate],
    goal: Predicate,
    depth: u32,
) -> Predicate {
    if depth > 32 {
        return goal;
    }
    let impls = sigs
        .impl_index
        .impls_for(items, goal.trait_ref.trait_, goal.self_ty);
    let mut matching = impls.filter_map(|imp| Some((imp, match_impl(items, sigs, imp, goal)?)));
    let (Some((imp, args)), None) = (matching.next(), matching.next()) else {
        return goal;
    };
    for p in sigs.impl_predicates.get(imp).into_iter().flatten() {
        let p = normalize_predicate(items, sigs, p.subst(&args));
        if !holds(items, sigs, env, p) {
            return unmet_leaf(items, sigs, env, p, depth + 1);
        }
    }
    goal
}

/// Unifies two `impl` headers, their types and trait arguments in turn,
/// each block's parameters standing for any type, consistently (so
/// `impl<T> From<T> for T` and `impl From<A> for B` do not overlap, nor
/// do `impl<T> From<T> for T` and `impl<X> From<X> for W<X>`, as
/// `X = W<X>` has no solution). Gives `b`'s header with what they share,
/// its unconstrained parameters as `_`, if they may be for the same
/// types.
fn unify_headers(a: &[Ty], b: &[Ty]) -> Option<Vec<Ty>> {
    let bound = unify_header_types(a, b)?;
    let mut subst = HeaderSubstitution::new(&bound);
    Some(b.iter().map(|&ty| subst.apply(true, ty, 0)).collect())
}

/// A type in one block's header, and which block.
type HeaderSide = (bool, Ty);
type HeaderBindings = rustc_hash::FxHashMap<(bool, u32), HeaderSide>;

fn resolve_header_binding(bound: &HeaderBindings, (mut side, mut ty): HeaderSide) -> HeaderSide {
    while let TyKind::Param(p) = ty.kind()
        && let Some(&next) = bound.get(&(side, p.index))
    {
        (side, ty) = next;
    }
    (side, ty)
}

fn unify_header_types(a: &[Ty], b: &[Ty]) -> Option<HeaderBindings> {
    if a.len() != b.len() {
        return None;
    }
    unify_header_equations(a.iter().zip(b).map(|(&a, &b)| ((false, a), (true, b))))
}

fn unify_header_equations(
    equations: impl IntoIterator<Item = (HeaderSide, HeaderSide)>,
) -> Option<HeaderBindings> {
    unify_header_equations_with(equations, HeaderBindings::default(), &|_, _| None)
}

fn unify_header_equations_with(
    equations: impl IntoIterator<Item = (HeaderSide, HeaderSide)>,
    mut bound: HeaderBindings,
    output: &impl Fn(&HeaderBindings, HeaderSide) -> Option<HeaderSide>,
) -> Option<HeaderBindings> {
    fn occurs(bound: &HeaderBindings, var: (bool, u32), ty: HeaderSide, depth: u32) -> bool {
        let (side, ty) = resolve_header_binding(bound, ty);
        if depth > 64 {
            return false;
        }
        match ty.kind() {
            TyKind::Param(p) => (side, p.index) == var,
            TyKind::Adt(_, list) | TyKind::Tuple(list) => list
                .iter()
                .any(|&t| occurs(bound, var, (side, t), depth + 1)),
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) | TyKind::Slice(t) => {
                occurs(bound, var, (side, t), depth + 1)
            }
            TyKind::Array(t, len) => {
                occurs(bound, var, (side, t), depth + 1)
                    || occurs(bound, var, (side, len), depth + 1)
            }
            TyKind::Dynamic(object) => object
                .args
                .iter()
                .chain(object.assoc_tys)
                .any(|&t| occurs(bound, var, (side, t), depth + 1)),
            TyKind::FnPtr(sig) => sig
                .inputs_output
                .iter()
                .any(|&t| occurs(bound, var, (side, t), depth + 1)),
            _ => false,
        }
    }
    fn unify(
        bound: &mut HeaderBindings,
        a: HeaderSide,
        b: HeaderSide,
        depth: u32,
        output: &impl Fn(&HeaderBindings, HeaderSide) -> Option<HeaderSide>,
    ) -> bool {
        if depth > 64 {
            return true;
        }
        let (a, b) = (
            resolve_header_binding(bound, a),
            resolve_header_binding(bound, b),
        );
        let rewritten_a = output(bound, a).unwrap_or(a);
        let rewritten_b = output(bound, b).unwrap_or(b);
        if rewritten_a != a || rewritten_b != b {
            return unify(bound, rewritten_a, rewritten_b, depth + 1, output);
        }
        let mut all = |xs: &[Ty], ys: &[Ty]| {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(&s, &t)| unify(bound, (a.0, s), (b.0, t), depth + 1, output))
        };
        match (a.1.kind(), b.1.kind()) {
            (TyKind::Error, _) | (_, TyKind::Error) => true,
            // Residual variables in an intersected header are unconstrained.
            (TyKind::Infer(_), _) | (_, TyKind::Infer(_)) => true,
            // A projection can evaluate to either side. Do not bind an
            // unrelated generic variable by assuming its output is injective.
            (TyKind::Alias(_), _) | (_, TyKind::Alias(_)) => true,
            (TyKind::Param(p), TyKind::Param(q)) if a.0 == b.0 && p.index == q.index => true,
            (TyKind::Param(p), _) => {
                let var = (a.0, p.index);
                !occurs(bound, var, b, 0) && bound.insert(var, b).is_none()
            }
            (_, TyKind::Param(q)) => {
                let var = (b.0, q.index);
                !occurs(bound, var, a, 0) && bound.insert(var, a).is_none()
            }
            (TyKind::Adt(x, xs), TyKind::Adt(y, ys)) => x == y && all(xs, ys),
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => all(xs, ys),
            (TyKind::Ref(m, x), TyKind::Ref(n, y))
            | (TyKind::RawPtr(m, x), TyKind::RawPtr(n, y)) => {
                m == n && unify(bound, (a.0, x), (b.0, y), depth + 1, output)
            }
            (TyKind::Array(x, m), TyKind::Array(y, n)) => {
                unify(bound, (a.0, m), (b.0, n), depth + 1, output)
                    && unify(bound, (a.0, x), (b.0, y), depth + 1, output)
            }
            (TyKind::Slice(x), TyKind::Slice(y)) => {
                unify(bound, (a.0, x), (b.0, y), depth + 1, output)
            }
            (TyKind::Dynamic(x), TyKind::Dynamic(y)) => {
                x.trait_ == y.trait_
                    && x.auto_traits == y.auto_traits
                    && x.assoc_names == y.assoc_names
                    && all(x.args, y.args)
                    && all(x.assoc_tys, y.assoc_tys)
            }
            (TyKind::FnPtr(x), TyKind::FnPtr(y)) => {
                x.is_variadic == y.is_variadic
                    && x.is_unsafe == y.is_unsafe
                    && x.abi == y.abi
                    && all(x.inputs_output, y.inputs_output)
            }
            _ => a.1 == b.1,
        }
    }
    equations
        .into_iter()
        .all(|(a, b)| unify(&mut bound, a, b, 0, output))
        .then_some(bound)
}

struct HeaderSubstitution<'a> {
    bound: &'a HeaderBindings,
    // Interned types can repeat the same argument many times, including
    // through bindings to other parameters. Depth preserves the cutoff for
    // a node that is also reached through a longer path.
    memo: rustc_hash::FxHashMap<(HeaderSide, u32), Ty>,
}

impl<'a> HeaderSubstitution<'a> {
    fn new(bound: &'a HeaderBindings) -> Self {
        Self {
            bound,
            memo: Default::default(),
        }
    }

    fn apply(&mut self, side: bool, ty: Ty, depth: u32) -> Ty {
        let (side, ty) = resolve_header_binding(self.bound, (side, ty));
        if depth > 64 || !ty.has_params() {
            return ty;
        }
        let key = ((side, ty), depth);
        if let Some(&known) = self.memo.get(&key) {
            return known;
        }
        let mut subst = |ty| self.apply(side, ty, depth + 1);
        let result = match ty.kind() {
            TyKind::Param(_) => Ty::infer(crate::ty::InferVar(0)),
            TyKind::Adt(adt, list) => Ty::new(TyKind::Adt(adt, crate::ty::map_list(list, subst))),
            TyKind::Tuple(list) => Ty::tuple(crate::ty::map_list(list, subst)),
            TyKind::Ref(m, t) => Ty::new(TyKind::Ref(m, subst(t))),
            TyKind::RawPtr(m, t) => Ty::raw_ptr(m, subst(t)),
            TyKind::Array(t, len) => Ty::array_of(subst(t), subst(len)),
            TyKind::Slice(t) => Ty::slice(subst(t)),
            TyKind::Alias(alias) => Ty::alias(alias.map_args(subst)),
            TyKind::FnPtr(signature) => Ty::new(TyKind::FnPtr(signature.map(subst))),
            TyKind::Dynamic(object) => Ty::new(TyKind::Dynamic(crate::DynTy {
                quantified: object.quantified.map(&mut subst),
                callable: object.callable.map(&mut subst),
                args: crate::ty::map_list(object.args, &mut subst),
                assoc_tys: crate::ty::map_list(object.assoc_tys, subst),
                ..object
            })),
            _ => ty,
        };
        self.memo.insert(key, result);
        result
    }
}

fn substitute_impl_bounds(
    bound: &HeaderBindings,
    a_bounds: (&[Predicate], &[Projection]),
    b_bounds: (&[Predicate], &[Projection]),
) -> Bounds {
    let mut bounds = Bounds::default();
    let mut substitution = HeaderSubstitution::new(bound);
    for (side, (predicates, projections)) in [(false, a_bounds), (true, b_bounds)] {
        let mut subst = |ty| substitution.apply(side, ty, 0);
        bounds.predicates.extend(predicates.iter().map(|p| {
            Predicate {
                self_ty: subst(p.self_ty),
                trait_ref: TraitRef {
                    args: Ty::list(
                        &p.trait_ref
                            .args
                            .iter()
                            .copied()
                            .map(&mut subst)
                            .collect::<Vec<_>>(),
                    ),
                    ..p.trait_ref
                },
            }
        }));
        bounds
            .projections
            .extend(projections.iter().map(|p| Projection {
                alias: p.alias.map_args(&mut subst),
                ty: subst(p.ty),
            }));
    }
    bounds
}

/// Whether two inherent impls can apply to the same receiver.
pub(super) fn inherent_impls_overlap(
    items: &ItemTree,
    sigs: &Signatures,
    a: ImplId,
    b: ImplId,
) -> bool {
    unify_header_types(&[sigs.impls[a]], &[sigs.impls[b]])
        .is_some_and(|bindings| !intersection_excluded_by_bounds(items, sigs, a, b, &bindings))
}

/// Reports `impl` blocks of a trait that overlap an earlier one (E0119);
/// gives the traits that have any.
fn check_overlap(
    items: &ItemTree,
    sigs: &Signatures,
    diagnostics: &mut Vec<Diagnostic>,
    checked: u32,
    orphans: &FxHashSet<ImplId>,
) -> Vec<TraitId> {
    let mut conflicted = Vec::new();
    let mut traits: Vec<(&TraitId, &Vec<ImplId>)> = items.trait_impls.iter().collect();
    traits.sort_by_key(|(t, _)| t.index());
    for (&t, impls) in traits {
        for (i, &later) in impls.iter().enumerate() {
            if later.index() < checked as usize || orphans.contains(&later) {
                continue;
            }
            let (Some(&b), Some(b_ref)) = (sigs.impls.get(later), sigs.impl_traits.get(later))
            else {
                continue;
            };
            let own = items.modules[items.impls[later].module].krate;
            // A type that did not resolve, or names an associated type
            // whose trait does not hold, was reported already.
            if b == Ty::ERROR || broken_header(items, sigs, later) {
                continue;
            }
            let b_header: Vec<Ty> = std::iter::once(b)
                .chain(b_ref.args.iter().copied())
                .map(|ty| coherence_header_ty(items, sigs, own, ty))
                .collect();
            let imp = &items.impls[later];
            let diagnostic = |header: &[Ty]| {
                let trait_ref = TraitRef {
                    args: Ty::list(&header[1..]),
                    ..*b_ref
                };
                let written = written_trait_ref(sigs, trait_ref.with_self(header[0]));
                Diagnostic {
                    file: imp.file,
                    range: imp.def_range,
                    message: format!(
                        "conflicting implementations of trait `{written}` for type `{}`",
                        header[0]
                    ),
                }
            };
            let mut leak_reported = false;
            for a in sigs.impl_index.earlier(items, sigs, t, i) {
                let (Some(&a_ty), Some(a_ref)) = (sigs.impls.get(a), sigs.impl_traits.get(a))
                else {
                    continue;
                };
                if a_ty == Ty::ERROR || orphans.contains(&a) || broken_header(items, sigs, a) {
                    continue;
                }
                let a_header: Vec<Ty> = std::iter::once(a_ty)
                    .chain(a_ref.args.iter().copied())
                    .map(|ty| coherence_header_ty(items, sigs, own, ty))
                    .collect();
                let Some(bindings) = unify_header_types(&a_header, &b_header) else {
                    continue;
                };
                let Some(bindings) =
                    refine_header_intersection(items, sigs, own, &a_header, &b_header, bindings)
                else {
                    continue;
                };
                if intersection_excluded_by_self_projections(
                    items,
                    sigs,
                    own,
                    [a, later],
                    [&a_header, &b_header],
                    &bindings,
                ) || intersection_excluded_by_bounds(items, sigs, a, later, &bindings)
                {
                    continue;
                }
                let mut subst = HeaderSubstitution::new(&bindings);
                let header: Vec<_> = b_header
                    .iter()
                    .map(|&ty| subst.apply(true, ty, 0))
                    .collect();
                let leaks = a_header.iter().zip(&header).any(|(&a, &b)| {
                    let a = subst.apply(false, a, 0);
                    flux_solve::fn_regions::callable_binder_mismatch(items, a, b)
                });
                if leaks {
                    // A later impl can have both a lint-only overlap and a
                    // hard overlap. Keep looking after the first lint.
                    if !leak_reported {
                        leak_reported = true;
                        match items.lint_level_at(
                            imp.module,
                            imp.file,
                            imp.def_range,
                            "coherence_leak_check",
                        ) {
                            flux_hir::LintLevel::Warn => {
                                items.record_lint_warning(diagnostic(&header))
                            }
                            flux_hir::LintLevel::Deny | flux_hir::LintLevel::Forbid => {
                                diagnostics.push(diagnostic(&header))
                            }
                            flux_hir::LintLevel::Allow | flux_hir::LintLevel::Expect => {}
                        }
                    }
                    continue;
                }
                diagnostics.push(diagnostic(&header));
                if !conflicted.contains(&b_ref.trait_) {
                    conflicted.push(b_ref.trait_);
                }
                break;
            }
        }
    }
    conflicted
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

/// `p`'s trait as rustc writes it, without the trailing arguments that
/// are their defaults: `PartialEq`, not `PartialEq<T>`, for `T: PartialEq`.
fn written_trait_ref(sigs: &Signatures, p: Predicate) -> String {
    let defaults = sigs
        .traits
        .get(p.trait_ref.trait_)
        .map_or(&[][..], |t| &t.defaults);
    let args = p.trait_ref.args;
    let mut len = args.len();
    while len > 0 {
        let before: Vec<Ty> = std::iter::once(p.self_ty)
            .chain(args[..len - 1].iter().copied())
            .collect();
        match defaults.get(len - 1).copied().flatten() {
            Some(default) if default.subst(&before) == args[len - 1] => len -= 1,
            _ => break,
        }
    }
    TraitRef {
        args: Ty::list(&args[..len]),
        ..p.trait_ref
    }
    .to_string()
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

#[cfg(test)]
mod coherence_tests {
    use super::*;

    #[test]
    fn header_substitution_reuses_shared_children_per_side_and_depth() {
        let deep = |mut ty, count| {
            for _ in 0..count {
                ty = Ty::tuple(&[ty, ty]);
            }
            ty
        };
        let left = Ty::int(crate::IntTy::U16);
        let right = Ty::int(crate::IntTy::U32);
        let param = Ty::param(0, Symbol::intern("T"));
        let bound =
            HeaderBindings::from_iter([((false, 0), (false, left)), ((true, 0), (true, right))]);
        let mut subst = HeaderSubstitution::new(&bound);
        let ty = deep(param, 32);
        assert_eq!(subst.apply(false, ty, 0), deep(left, 32));
        assert_eq!(subst.apply(true, ty, 0), deep(right, 32));
        // When the cutoff is reached before unbound children, leave them
        // intact even if this type was already substituted at a lower depth.
        let unbound = Ty::param(1, Symbol::intern("U"));
        let pair = Ty::tuple(&[unbound, unbound]);
        assert_ne!(subst.apply(true, pair, 0), pair);
        assert_eq!(subst.apply(true, pair, 64), pair);
        assert!(subst.memo.len() <= 68);
    }

    #[test]
    fn unresolved_impl_header_does_not_prove_a_goal_impossible() {
        let (_, _, hir) = flux_hir::lower_text_bare(
            "incomplete.rs",
            "trait Bound {} struct Local; impl Bound for Local {}",
        );
        assert!(hir.diagnostics.is_empty());
        let (mut sigs, errors) = crate::signature::signatures(&hir.items);
        assert!(errors.is_empty());
        let (imp, _) = hir.items.impls.iter().next().expect("fixture impl");
        let trait_ref = sigs.impl_traits[imp];
        let self_ty = sigs.impls[imp];
        let own = hir.items.modules[hir.items.traits[trait_ref.trait_].loc.module].krate;
        sigs.impl_traits = Default::default();
        assert!(!coherence_goal_impossible(
            &hir.items,
            &sigs,
            own,
            Predicate { self_ty, trait_ref },
            &mut Vec::new()
        ));
    }
}
