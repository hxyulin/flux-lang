//! Orphan rules, impl-header unification, and trait overlap/coherence checks.

use rustc_hash::FxHashMap;

use super::*;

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
pub(super) fn orphan_error(
    items: &ItemTree,
    sigs: &Signatures,
    id: ImplId,
) -> Option<(TextRange, String)> {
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
        .find_map(|&ty| match orphan_input_head(items, ty).kind() {
            TyKind::Param(param) => imp
                .generics
                .params
                .iter()
                .find(|p| p.name == param.name && !p.is_const())
                .map(|p| (p.range, Some(p.name))),
            TyKind::Alias(_) => Some((imp.def_range, None)),
            _ => None,
        });
    if let Some((range, name)) = uncovered {
        let message = match (name, first.is_some()) {
            (Some(name), true) => format!(
                "type parameter `{name}` must be covered by another type when it appears before the first local type"
            ),
            (Some(name), false) => format!(
                "type parameter `{name}` must be used as an argument to some local type (e.g., `MyStruct<{name}>`)"
            ),
            (None, true) => {
                "associated type must be covered by another type when it appears before the first local type"
                    .to_owned()
            }
            (None, false) => {
                "only traits defined in the current crate can be implemented for arbitrary types"
                    .to_owned()
            }
        };
        return Some((range, message));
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
pub(super) fn broken_alias(items: &ItemTree, sigs: &Signatures, env: &[Predicate], ty: Ty) -> bool {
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
pub(super) fn collect_aliases(ty: Ty, out: &mut Vec<AliasTy>) {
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

/// Unifies two `impl` headers, their types and trait arguments in turn,
/// each block's parameters standing for any type, consistently (so
/// `impl<T> From<T> for T` and `impl From<A> for B` do not overlap, nor
/// do `impl<T> From<T> for T` and `impl<X> From<X> for W<X>`, as
/// `X = W<X>` has no solution). Gives `b`'s header with what they share,
/// its unconstrained parameters as `_`, if they may be for the same
/// types.
pub(super) fn unify_headers(a: &[Ty], b: &[Ty]) -> Option<Vec<Ty>> {
    let bound = unify_header_types(a, b)?;
    let mut subst = HeaderSubstitution::new(&bound);
    Some(b.iter().map(|&ty| subst.apply(true, ty, 0)).collect())
}

/// A type in one block's header, and which block.
type HeaderSide = (bool, Ty);
type HeaderBindings = FxHashMap<(bool, u32), HeaderSide>;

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
                    && x.assoc_traits == y.assoc_traits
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
    memo: FxHashMap<(HeaderSide, u32), Ty>,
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
pub(crate) fn inherent_impls_overlap(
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
pub(super) fn check_overlap(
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
        // Cache `broken_header` and normalized coherence headers per `(imp, own)`
        // within each trait so checking `O(k^2)` pairs does not normalize each
        // impl header `O(k)` times.
        let mut broken_cache: FxHashMap<ImplId, bool> = FxHashMap::default();
        let mut header_cache: FxHashMap<(ImplId, flux_hir::CrateId), Vec<Ty>> =
            FxHashMap::default();
        let is_broken = |cache: &mut FxHashMap<ImplId, bool>, imp: ImplId| {
            *cache
                .entry(imp)
                .or_insert_with(|| broken_header(items, sigs, imp))
        };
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
            if b == Ty::ERROR || is_broken(&mut broken_cache, later) {
                continue;
            }
            let b_header = header_cache
                .entry((later, own))
                .or_insert_with(|| {
                    std::iter::once(b)
                        .chain(b_ref.args.iter().copied())
                        .map(|ty| coherence_header_ty(items, sigs, own, ty))
                        .collect()
                })
                .clone();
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
                if a_ty == Ty::ERROR || orphans.contains(&a) || is_broken(&mut broken_cache, a) {
                    continue;
                }
                let a_header = header_cache.entry((a, own)).or_insert_with(|| {
                    std::iter::once(a_ty)
                        .chain(a_ref.args.iter().copied())
                        .map(|ty| coherence_header_ty(items, sigs, own, ty))
                        .collect()
                });
                let Some(bindings) = unify_header_types(a_header, &b_header) else {
                    continue;
                };
                let Some(bindings) =
                    refine_header_intersection(items, sigs, own, a_header, &b_header, bindings)
                else {
                    continue;
                };
                if intersection_excluded_by_self_projections(
                    items,
                    sigs,
                    own,
                    [a, later],
                    [a_header.as_slice(), b_header.as_slice()],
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
