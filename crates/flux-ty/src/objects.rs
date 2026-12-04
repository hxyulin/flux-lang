//! Trait objects: `dyn Tr` as a type.
//!
//! A trait object's type ([`TyKind::Dynamic`]) is its trait, the
//! trait's generic arguments, and every associated type of the trait
//! and its supertraits, which must all be given (`dyn Iterator<Item =
//! u32>`). It implements its trait and their supertraits. Its lifetime
//! bound (`dyn Tr + 'a`) is a region slot, kept beside the type as
//! lifetimes are ([`crate::regions`]).
//!
//! What makes a trait usable as one (rustc's *dyn compatibility*), and
//! the supertraits and associated types an object of it has, are read
//! from the item tree alone by `flux_solve::objects`.

use flux_hir::{DynRef, ItemTree, ModuleId, TraitId};
use flux_intern::kw;
use flux_syntax::TextRange;

use flux_solve::objects::DynIncompatibility;

use crate::ty::{DynTy, symbol_list};
use crate::{Ty, TyKind, TypeScope};

/// The trait object behind a reference, raw pointer or owning Box target.
/// Its default methods must be collected even when no direct call names them.
pub fn unsize_trait(items: &ItemTree, target: Ty) -> Option<TraitId> {
    let target = flux_solve::pin_pointer(items, target).unwrap_or(target);
    let pointee = match target.kind() {
        TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee) => pointee,
        _ => flux_solve::box_pointee(target)
            .or_else(|| crate::shared_pointee(items, target))
            .or_else(|| crate::nonnull_pointee(items, target))?,
    };
    match pointee.kind() {
        TyKind::Dynamic(object) => Some(object.trait_),
        _ => None,
    }
}

/// Box's callable impl forwards each argument to the object it contains. A
/// matching independent input binder therefore needs no new lifetime proof.
pub fn forwards_callable_input_binder(items: &ItemTree, source: Ty, target: DynTy) -> bool {
    let Some(TyKind::Dynamic(source)) = flux_solve::box_pointee(source).map(Ty::kind) else {
        return false;
    };
    crate::fn_trait_kind(items, target.trait_).is_some()
        && source.trait_ == target.trait_
        && source.callable_signature().is_none()
        && target.callable_signature().is_none()
        && source.args == target.args
        && source.assoc_tys == target.assoc_tys
        && target
            .assoc_tys
            .iter()
            .all(|&ty| crate::regions::slots(items, ty) == 0)
}

/// The `Self` a trait object's bounds are resolved with: no type, so
/// that a default naming `Self` shows (E0393).
fn object_self() -> Ty {
    Ty::param(u32::MAX, kw::SelfUpper)
}

/// `core::ptr::drop_in_place`, if `core` has it: what a vtable's drop
/// function calls.
pub fn drop_in_place(items: &ItemTree) -> Option<flux_hir::FunctionId> {
    let id = *items
        .lang_fns
        .get(&flux_intern::Symbol::intern("drop_in_place"))?;
    items.functions[id].has_body.then_some(id)
}

/// The type `dyn Tr<..> + 'a` stands for, written in `module`: its
/// trait must be dyn compatible (E0038), give every associated type
/// (E0191), and be the only trait (E0225; flux has no auto traits).
pub(crate) fn resolve_dyn(
    items: &ItemTree,
    module: ModuleId,
    d: &DynRef,
    scope: TypeScope<'_>,
    range: TextRange,
    errors: &mut Vec<(TextRange, String)>,
) -> Ty {
    let fail = |errors: &mut Vec<(TextRange, String)>, at: TextRange, message: String| {
        errors.push((at, message));
        Ty::ERROR
    };
    let mut resolved = Vec::new();
    for bound in &d.bounds {
        let (trait_, error) = items.resolve_trait(module, bound);
        if let Some(error) = error {
            errors.push(error);
        }
        let Some(trait_) = trait_ else {
            return Ty::ERROR;
        };
        resolved.push((bound, trait_));
    }
    // The principal can be written after marker bounds. Pure auto-trait
    // objects choose a canonical principal independent of source ordering.
    let (first, t) = resolved
        .iter()
        .copied()
        .find(|&(_, t)| !flux_solve::traits::is_auto_trait(items, t))
        .or_else(|| resolved.iter().copied().min_by_key(|&(_, t)| t))
        .expect("nonempty dyn bounds");
    let mut auto_traits = Vec::new();
    for &(extra, marker) in &resolved {
        if std::ptr::eq(first, extra)
            || marker == t && flux_solve::traits::is_auto_trait(items, marker)
        {
            continue;
        }
        if !flux_solve::traits::is_auto_trait(items, marker) {
            return fail(
                errors,
                extra.range,
                "only auto traits can be used as additional traits in a trait object".into(),
            );
        }
        if extra
            .path
            .args(extra.path.segments.len().saturating_sub(1))
            .is_some()
        {
            return fail(
                errors,
                extra.range,
                "auto traits do not take generic arguments".into(),
            );
        }
        let bound = crate::TraitRef {
            trait_: marker,
            name: items.traits[marker].name,
            args: Ty::list(&[]),
        };
        if !auto_traits.contains(&bound) {
            auto_traits.push(bound);
        }
    }
    if resolved
        .iter()
        .any(|&(bound, _)| !std::ptr::eq(bound, first) && !bound.bound_lifetimes.is_empty())
    {
        return fail(
            errors,
            range,
            "quantified auto-trait bounds are not supported yet".into(),
        );
    }
    auto_traits.sort_by_key(|bound| bound.trait_);
    let path = &first.path;
    let last = path.segments.len().saturating_sub(1);
    let name_range = path.range(last, first.range);
    // The path and its arguments, where rustc reports what they lack.
    let path_range = match (path.ranges.first(), path.args(last)) {
        (Some(start), Some(args)) => TextRange::new(start.start(), args.range.end()),
        (Some(start), None) => TextRange::new(start.start(), name_range.end()),
        _ => first.range,
    };
    let self_ty = object_self();
    let Some((trait_ref, mut projections)) =
        crate::traits::trait_ref(items, module, t, first, self_ty, scope, errors)
    else {
        return Ty::ERROR;
    };
    let data = &items.traits[t];
    for (i, &arg) in trait_ref.args.iter().enumerate() {
        if crate::uses_param(arg, u32::MAX) {
            let param = data.generics.params[i].name;
            return fail(
                errors,
                name_range,
                format!("the type parameter `{param}` must be explicitly specified"),
            );
        }
    }
    if let Some(reason) = flux_solve::objects::dyn_incompatibility(items, t) {
        // rustc points at the trait for its supertraits' `Self`.
        let at = if reason == DynIncompatibility::SelfInSupertrait {
            name_range
        } else {
            d.range
        };
        return fail(
            errors,
            at,
            format!("the trait `{}` is not dyn compatible", data.name),
        );
    }
    let inherited = inherited_projections(items, trait_ref, self_ty, scope, errors);
    for projection in inherited {
        if let Some(existing) = projections.iter().find(|p| p.alias == projection.alias) {
            if existing.ty != projection.ty {
                return fail(
                    errors,
                    d.range,
                    "conflicting associated type bounds in trait object".into(),
                );
            }
        } else {
            projections.push(projection);
        }
    }
    let assoc = flux_solve::objects::dyn_assoc(items, t);
    let mut names = Vec::new();
    let mut tys = Vec::new();
    let mut missing = Vec::new();
    for (owner, name) in assoc {
        if names.contains(&name) {
            return fail(
                errors,
                d.range,
                "trait objects of traits with two associated types of one name are not supported yet"
                    .into(),
            );
        }
        let given = projections
            .iter()
            .find(|p| p.alias.name == name && p.alias.trait_ == owner)
            .or_else(|| projections.iter().find(|p| p.alias.name == name));
        match given {
            Some(p) => {
                names.push(name);
                tys.push(p.ty);
            }
            None => missing.push(name),
        }
    }
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().map(|n| format!("`{n}`")).collect();
        let (kind, list) = match list.as_slice() {
            [one] => ("type", one.clone()),
            [init @ .., last] => ("types", format!("{} and {last}", init.join(", "))),
            [] => unreachable!(),
        };
        let at = if path.args(last).is_some() {
            path_range
        } else {
            name_range
        };
        return fail(
            errors,
            at,
            format!(
                "the value of the associated {kind} {list} in `{}` must be specified",
                data.name
            ),
        );
    }
    if tys.contains(&Ty::ERROR) {
        return Ty::ERROR;
    }
    // A callable with only bound input regions stores none of those regions
    // in the object. Resolve the written input tuple to distinguish genuinely
    // elided regions from free/static regions hidden behind aliases.
    let callable_inputs = crate::fn_trait_kind(items, t).is_some()
        && tys
            .iter()
            .all(|&ty| crate::regions::slots(items, ty) == 0 && !mentions_object(ty))
        && path.args(last).is_some_and(|written| {
            if !written.parenthesized {
                return false;
            }
            let ([input], [tuple]) = (&*written.types, trait_ref.args) else {
                return false;
            };
            if tuple.has_params() || mentions_object(*tuple) {
                return false;
            }
            let mut walker = crate::regions::Walker::new(items, module, Vec::new());
            walker.scope = scope;
            walker.elided = crate::regions::Elided::Fresh;
            let regions = walker.regions(input, *tuple);
            walker.errors.is_empty()
                && regions.iter().enumerate().all(|(i, r)| {
                    // DynTy currently has no table for repeated/free input
                    // regions. Admit independent binders only, rather than lose
                    // correlations introduced by a lifetime-bearing type alias.
                    matches!(r, crate::regions::Region::Param(_)) && !regions[..i].contains(r)
                })
        });
    // A nested object with only a bound region has the same occurrence row
    // as it does in an ordinary type. Nested binders require another schema.
    fn represented_argument(items: &ItemTree, ty: Ty) -> bool {
        match ty.kind() {
            TyKind::Dynamic(object) => {
                object.args.iter().chain(object.assoc_tys).all(|&argument| {
                    crate::regions::slots(items, argument) == 0
                        && represented_argument(items, argument)
                }) && object.callable_signature().is_none()
                    && object.quantified_signature().is_none()
                    && items.traits[object.trait_].generics.lifetimes.is_empty()
            }
            TyKind::Alias(alias) => {
                // An ordinary abstract output can store the owner's written
                // lifetime row alongside the other object equality arguments.
                alias.family_lifetimes == 0
                    && alias.family_args.is_empty()
                    && alias.args.iter().all(|&ty| represented_argument(items, ty))
            }
            TyKind::FnPtr(_) | TyKind::Opaque(_) => false,
            _ => ty
                .children()
                .all(|child| represented_argument(items, child)),
        }
    }
    let represented = crate::fn_trait_kind(items, t).is_none()
        && trait_ref
            .args
            .iter()
            .chain(&tys)
            .all(|&ty| represented_argument(items, ty));
    let callable = if !callable_inputs && crate::fn_trait_kind(items, t).is_some() {
        let bound = d
            .bounds
            .iter()
            .find(|bound| items.resolve_trait(module, bound).0 == Some(t));
        bound.and_then(|bound| {
            let written = callable_type_ref(&bound.path, &bound.bound_lifetimes)?;
            let flux_hir::TypeRef::FnPtr {
                bound_lifetimes,
                params,
                ret,
                ..
            } = written
            else {
                return None;
            };
            let [tuple] = trait_ref.args else {
                return None;
            };
            let TyKind::Tuple(types) = tuple.kind() else {
                return None;
            };
            let signature = crate::FnSigTy::new(types, *tys.first()?, false);
            let description = crate::fn_regions::describe(
                items,
                crate::fn_regions::Scope {
                    module,
                    self_impl: scope.self_impl,
                    defaults: scope.defaults,
                },
                &bound_lifetimes,
                &params,
                &ret,
                signature,
                errors,
            );
            Some(crate::FnSigTy {
                regions: Some(description.regions),
                ..signature
            })
        })
    } else {
        None
    };
    if trait_ref
        .args
        .iter()
        .chain(&tys)
        .any(|&ty| crate::regions::slots(items, ty) > 0 || mentions_object(ty))
        && !callable_inputs
        && !represented
        && callable.is_none()
        && first.bound_lifetimes.is_empty()
    {
        return fail(
            errors,
            range,
            "references and trait objects in trait objects' arguments are not supported yet".into(),
        );
    }
    let mut object = DynTy {
        quantified: None,
        callable: callable.map(|signature| Ty::new(TyKind::FnPtr(signature))),
        auto_traits: crate::ty::object_auto_traits(&auto_traits),
        trait_: t,
        name: data.name,
        args: trait_ref.args,
        assoc_names: symbol_list(&names),
        assoc_tys: Ty::list(&tys),
    };
    if !first.bound_lifetimes.is_empty() && crate::fn_trait_kind(items, t).is_none() {
        let Some((params, signature)) = quantified_type_ref(items, path, object) else {
            return fail(
                errors,
                range,
                "quantified object argument regions are not supported yet".into(),
            );
        };
        let description = crate::fn_regions::describe(
            items,
            crate::fn_regions::Scope {
                module,
                self_impl: scope.self_impl,
                defaults: scope.defaults,
            },
            &first.bound_lifetimes,
            &params,
            &flux_hir::TypeRef::Tuple(Box::default()),
            signature,
            errors,
        );
        let owners = data.generics.lifetimes.len();
        let principal = &description.regions.inputs_output[..owners];
        if !description.regions.projections.is_empty()
            || principal
                .iter()
                .any(|row| !matches!(&**row, [crate::FnRegion::Bound(_)]))
            || (0..description.regions.bound).any(|index| {
                !principal
                    .iter()
                    .any(|row| **row == [crate::FnRegion::Bound(index)])
            })
        {
            return fail(
                errors,
                range,
                "quantified object binders outside principal lifetimes are not supported yet"
                    .into(),
            );
        }
        object.quantified = Some(Ty::new(TyKind::FnPtr(crate::FnSigTy {
            regions: Some(description.regions),
            ..signature
        })));
    }
    Ty::new(TyKind::Dynamic(object))
}

/// Whether `ty` contains a trait object.
fn mentions_object(ty: Ty) -> bool {
    ty.is_dyn() || ty.children().any(mentions_object)
}

/// Object metadata can be reused when only auto-trait bounds are erased.
pub fn same_principal(a: Ty, b: Ty) -> bool {
    matches!((a.kind(), b.kind()), (TyKind::Dynamic(x), TyKind::Dynamic(y))
        if x.trait_ == y.trait_ && x.args == y.args && x.assoc_names == y.assoc_names && x.assoc_tys == y.assoc_tys && x.quantified == y.quantified)
}

/// Explicit and inherited marker bounds survive an object upcast.
pub fn retains_auto_traits(sigs: &crate::Signatures, source: Ty, target: Ty) -> bool {
    let (TyKind::Dynamic(from), TyKind::Dynamic(to)) = (source.kind(), target.kind()) else {
        return false;
    };
    let bounds = flux_solve::traits::dyn_bounds(sigs, source, from);
    to.auto_traits
        .iter()
        .all(|marker| bounds.iter().any(|bound| bound.trait_ref == *marker))
}

/// Marker-only objects have no method slots beyond the common vtable header.
pub fn is_auto_object(items: &ItemTree, ty: Ty) -> bool {
    matches!(ty.kind(), TyKind::Dynamic(object) if flux_solve::traits::is_auto_trait(items, object.trait_))
}

/// Instantiates associated equalities fixed by a principal's supertrait graph.
/// These constraints are part of the trait declaration, not required syntax on
/// every object use, such as `dyn IteratorOfBytes` inheriting `Item = u8`.
pub(crate) fn inherited_projections(
    items: &ItemTree,
    principal: crate::TraitRef,
    self_ty: Ty,
    scope: TypeScope<'_>,
    errors: &mut Vec<(TextRange, String)>,
) -> Vec<crate::Projection> {
    let mut pending = vec![principal];
    let mut visited = std::collections::HashSet::new();
    let mut result = Vec::new();
    while let Some(current) = pending.pop() {
        if !visited.insert(current.trait_) {
            continue;
        }
        let data = &items.traits[current.trait_];
        let names = crate::generic_names(
            items,
            Some(flux_hir::Owner::Trait(current.trait_)),
            &flux_hir::Generics::default(),
        );
        let local = TypeScope {
            self_ty: Some(Ty::param(0, kw::SelfUpper)),
            generics: &names,
            defaults: scope.defaults,
            ..TypeScope::default()
        };
        let arguments: Vec<_> = std::iter::once(self_ty)
            .chain(current.args.iter().copied())
            .collect();
        let bounds = data.supertraits.iter().chain(data.generics.predicates.iter().filter(|p| {
            matches!(&p.ty, flux_hir::TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper))
        }).map(|p| &p.bound));
        for bound in bounds {
            if let Some((edge, equalities)) = crate::traits::resolve_bound(
                items,
                data.loc.module,
                bound,
                Ty::param(0, kw::SelfUpper),
                local,
                errors,
            ) {
                result.extend(
                    equalities
                        .into_iter()
                        .map(|equality| equality.subst(&arguments)),
                );
                pending.push(crate::TraitRef {
                    args: crate::ty::map_list(edge.args, |ty| ty.subst(&arguments)),
                    ..edge
                });
            }
        }
    }
    result
}

/// The bare-function syntax used to build a callable object's relative region recipe.
pub(crate) fn callable_type_ref(
    path: &flux_hir::Path,
    names: &[flux_intern::Symbol],
) -> Option<flux_hir::TypeRef> {
    let args = path.args(path.segments.len().checked_sub(1)?)?;
    if !args.parenthesized {
        return None;
    }
    let [flux_hir::TypeRef::Tuple(params)] = &*args.types else {
        return None;
    };
    let ret = args
        .bindings
        .iter()
        .find(|binding| binding.name.as_str() == "Output")?
        .ty
        .clone();
    Some(flux_hir::TypeRef::FnPtr {
        bound_lifetimes: names.into(),
        params: params.clone(),
        ret: Box::new(ret),
        is_unsafe: false,
        is_variadic: false,
        abi: flux_hir::Abi::Rust,
    })
}

/// A function-region schema with one reference per principal lifetime, then
/// type and equality arguments as parameters. No region can escape its binder.
pub(crate) fn quantified_type_ref(
    items: &ItemTree,
    path: &flux_hir::Path,
    object: DynTy,
) -> Option<(Vec<flux_hir::TypeRef>, crate::FnSigTy)> {
    use flux_hir::TypeRef;
    let written = path.args(path.segments.len().checked_sub(1)?)?;
    let count = items.traits[object.trait_].generics.lifetimes.len();
    if written.lifetimes.len() != count {
        return None;
    }
    let mut params = Vec::new();
    let mut types = Vec::new();
    for &lifetime in &written.lifetimes {
        params.push(TypeRef::Ref {
            lifetime: Some(lifetime),
            amp: lifetime.range,
            mutable: false,
            pointee: Box::new(TypeRef::Tuple(Box::default())),
        });
        types.push(Ty::new(TyKind::Ref(crate::Mutability::Not, Ty::UNIT)));
    }
    for (i, &ty) in object.args.iter().enumerate() {
        let argument = written.types.get(i).cloned().or_else(|| {
            (crate::regions::slots(items, ty) == 0 && !ty.has_params())
                .then_some(TypeRef::Tuple(Box::default()))
        })?;
        params.push(argument);
        types.push(ty);
    }
    for (&name, &ty) in object.assoc_names.iter().zip(object.assoc_tys) {
        let binding = written
            .bindings
            .iter()
            .find(|binding| binding.name == name)?;
        params.push(binding.ty.clone());
        types.push(ty);
    }
    Some((params, crate::FnSigTy::new(&types, Ty::UNIT, false)))
}
