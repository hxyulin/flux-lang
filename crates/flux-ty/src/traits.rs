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

mod check_impl;
mod coherence;
mod wf;

pub use check_impl::check_impls;
pub(super) use coherence::inherent_impls_overlap;
pub use wf::{WfScope, check_supertrait_cycles, check_trivial_bounds, check_well_formed};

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
