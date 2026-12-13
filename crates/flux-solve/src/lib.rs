//! Trait solving, and the queries over [`Signatures`] and the item tree
//! that the solver and the type checker share: whether a predicate holds
//! outside of bodies and what associated types normalize to
//! ([`traits`]), the types of what values hold ([`fields`]), and whether
//! a type may be unsized ([`maybe_unsized`]).
//!
//! Of the type checker's crates it depends on `flux-ty-ir` alone, so it
//! cannot reach into inference.

pub use flux_ty_ir::metadata::{transparent_object_tail, transparent_object_unsize};

pub mod fn_regions;
mod impl_headers;
mod query_cache;
pub use impl_headers::{ImplHeadersScope, remember_impl_headers};
pub use query_cache::{SolverQueriesScope, remember_solver_queries};
pub mod objects;
mod struct_fields;
pub mod traits;
pub mod type_identity;

pub use struct_fields::{
    FieldTypesScope, array_unsize, contents, field_types, fields, object_unsize,
    remember_field_types, substituted_variant_fields, variant_fields, variants,
};

use flux_arena::LayeredArenaMap;
use flux_hir::{Generics, ItemTree, Owner, Struct, StructId, TypeRef};
use flux_intern::{Symbol, kw, sym};
use flux_ty_ir::{
    ClosureArgs, ClosureKind, ConstInstance, DynTy, FnSig, FnSigTy, Instance, Mutability,
    OpaqueSig, Predicate, Signatures, Ty, TyKind, constrains_param, fn_trait_kind, impl_index,
    max_param, metadata, params_of, regions, ty,
};

/// Which generic parameters of an item in `owner` with its own
/// `generics` have no implicit `Sized` bound, in the order of
/// `flux_ty::generic_names`: a trait's `Self`, and those bounded `?Sized`.
pub fn unsized_params(items: &ItemTree, owner: Option<Owner>, own: &Generics) -> Vec<bool> {
    let mut out = Vec::new();
    if let Some(Owner::Trait(_)) = owner {
        out.push(true);
    }
    out.extend(
        items
            .owner_generics(owner)
            .into_iter()
            .chain([own])
            .flat_map(|g| g.params.iter().map(|p| p.maybe_unsized)),
    );
    out
}

/// Whether values of `ty` may have no size known at compile time: a
/// slice, `str`, or a generic parameter without an implicit `Sized`
/// bound (`unsized_params`, by index) that none of `bounds` says is
/// `Sized`.
pub fn maybe_unsized(
    items: &ItemTree,
    sigs: &Signatures,
    ty: Ty,
    unsized_params: &[bool],
    bounds: &[Predicate],
) -> bool {
    if bounds
        .iter()
        .any(|bound| bound.self_ty == ty && trait_requires_sized(items, bound.trait_ref.trait_))
    {
        return false;
    }
    let mut tail = metadata::tail(Some(&sigs.structs), ty, |id| items.structs[id].is_enum());
    for _ in 0..8 {
        if !tail.has_aliases_or_opaques() {
            break;
        }
        let normalized = traits::normalize(items, sigs, &[], tail);
        let next = metadata::tail(Some(&sigs.structs), normalized, |id| {
            items.structs[id].is_enum()
        });
        if next == tail {
            break;
        }
        tail = next;
    }
    maybe_unsized_with(items, Some(&sigs.structs), tail, unsized_params, bounds)
}

pub fn maybe_unsized_with(
    items: &ItemTree,
    fields: Option<&LayeredArenaMap<Struct, &'static [Ty]>>,
    ty: Ty,
    unsized_params: &[bool],
    bounds: &[Predicate],
) -> bool {
    if bounds
        .iter()
        .any(|bound| bound.self_ty == ty && trait_requires_sized(items, bound.trait_ref.trait_))
    {
        return false;
    }
    let ty = metadata::tail(fields, ty, |id| items.structs[id].is_enum());
    match ty.kind() {
        TyKind::Alias(alias) => {
            items.traits[alias.trait_]
                .types
                .iter()
                .any(|t| t.name == alias.name && t.maybe_unsized)
                && !bounds
                    .iter()
                    .any(|b| b.self_ty == ty && trait_requires_sized(items, b.trait_ref.trait_))
        }
        TyKind::Param(p) => {
            unsized_params.get(p.index as usize) == Some(&true)
                && !bounds
                    .iter()
                    .any(|b| b.self_ty == ty && trait_requires_sized(items, b.trait_ref.trait_))
        }
        // Return-position `impl Trait` is implicitly `Sized` unless `?Sized`
        // (currently rejected at lowering). Check explicit bounds if ever relaxed.
        TyKind::Opaque(_) => false,
        _ => ty.is_unsized(),
    }
}

/// A supertrait's Self bound applies even before its signature is installed.
pub fn trait_requires_sized(items: &ItemTree, root: flux_hir::TraitId) -> bool {
    let data = &items.traits[root];
    if data.lang == Some(sym::sized) {
        return true;
    }
    if data.supertraits.is_empty() && data.generics.predicates.is_empty() {
        return false;
    }
    let mut work = vec![root];
    let mut seen = Vec::new();
    while let Some(id) = work.pop() {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let data = &items.traits[id];
        if data.lang == Some(sym::sized) {
            return true;
        }
        for bound in data.supertraits.iter().chain(
            data.generics
                .predicates
                .iter()
                .filter(|p| matches!(&p.ty, TypeRef::Path(path) if path.as_name() == Some(kw::SelfUpper)))
                .map(|p| &p.bound),
        ) {
            if let (Some(target), _) = items.resolve_trait(data.loc.module, bound) {
                work.push(target);
            }
        }
    }
    false
}

/// What `ty` holds if it is `alloc`'s `Box<T>` (`#[lang = "owned_box"]`),
/// which dereferences as a built-in pointer that owns its value does, as
/// rustc's: moves out of `*b`, and `*b` is mutable where `b` is.
pub fn box_pointee(ty: Ty) -> Option<Ty> {
    box_parts(ty).map(|(pointee, _)| pointee)
}

/// The pointee and allocator of the owned-box language type.
pub fn box_parts(ty: Ty) -> Option<(Ty, Ty)> {
    let TyKind::Adt(adt, args) = ty.kind() else {
        return None;
    };
    let [pointee, allocator] = *args else {
        return None;
    };
    (Some(adt.strukt) == flux_hir::owned_box()).then_some((pointee, allocator))
}

/// Pointees of boxes that retain the same allocator during unsizing.
pub fn box_unsize_pointees(from: Ty, to: Ty) -> Option<(Ty, Ty)> {
    let ((from, source), (to, target)) = (box_parts(from)?, box_parts(to)?);
    (source == target).then_some((from, to))
}

/// The pointer stored by the trusted core Pin wrapper.
pub fn pin_pointer(items: &ItemTree, ty: Ty) -> Option<Ty> {
    let TyKind::Adt(adt, args) = ty.kind() else {
        return None;
    };
    if !is_lang(items, adt.strukt, sym::pin) {
        return None;
    }
    args.first().copied()
}

/// The owner of a supported pinned method receiver.
pub fn pin_pointee(items: &ItemTree, ty: Ty) -> Option<Ty> {
    let pointer = pin_pointer(items, ty)?;
    match pointer.kind() {
        TyKind::Ref(_, target) => Some(target),
        _ => box_pointee(pointer),
    }
}

/// A pointer a method receiver may wrap `Self` in, as rustc's stable
/// receivers do: `&`, `&mut`, `Box`, `Rc`, `Arc` and `Pin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverWrap {
    Ref(Mutability),
    Box,
    Rc,
    Arc,
    Pin,
}

/// The outermost receiver pointer of `ty`, and the type it wraps.
pub fn receiver_wrap(items: &ItemTree, ty: Ty) -> Option<(ReceiverWrap, Ty)> {
    match ty.kind() {
        TyKind::Ref(m, pointee) => Some((ReceiverWrap::Ref(m), pointee)),
        _ if let Some(pointee) = box_pointee(ty) => Some((ReceiverWrap::Box, pointee)),
        TyKind::Adt(adt, args) if args.len() == 1 => {
            let wrap = if is_lang(items, adt.strukt, sym::arc) {
                ReceiverWrap::Arc
            } else if is_lang(items, adt.strukt, sym::rc) {
                ReceiverWrap::Rc
            } else if is_lang(items, adt.strukt, sym::pin) {
                ReceiverWrap::Pin
            } else {
                return None;
            };
            Some((wrap, args[0]))
        }
        _ => None,
    }
}

/// The pointers method receiver `receiver` wraps `self_ty` in, outermost
/// first; `None` if it is not `self_ty` behind such pointers.
pub fn receiver_shape(items: &ItemTree, receiver: Ty, self_ty: Ty) -> Option<Vec<ReceiverWrap>> {
    let mut shape = Vec::new();
    let mut ty = receiver;
    while ty != self_ty {
        let (wrap, inner) = receiver_wrap(items, ty)?;
        shape.push(wrap);
        ty = inner;
    }
    // `Pin` wraps a pointer, never `Self` itself.
    (shape.last() != Some(&ReceiverWrap::Pin)).then_some(shape)
}

/// Whether a receiver of `shape` is one besides `self`, `&self` and
/// `&mut self`, which method lookup finds through the type it wraps.
pub fn is_wrapped_receiver(shape: &[ReceiverWrap]) -> bool {
    !matches!(shape, [] | [ReceiverWrap::Ref(_)])
}

/// `ty` with the receiver pointers of `shape` removed, if it has them.
pub fn strip_receiver(items: &ItemTree, ty: Ty, shape: &[ReceiverWrap]) -> Option<Ty> {
    shape.iter().try_fold(ty, |ty, &want| {
        let (wrap, inner) = receiver_wrap(items, ty)?;
        (wrap == want).then_some(inner)
    })
}

/// Whether `strukt` is `core`'s struct with `#[lang = "{lang}"]`.
pub fn is_lang_struct(items: &ItemTree, strukt: StructId, lang: &str) -> bool {
    is_lang(items, strukt, Symbol::intern(lang))
}

pub(crate) fn is_lang(items: &ItemTree, strukt: StructId, lang: Symbol) -> bool {
    items.lang_enums.get(&lang) == Some(&strukt)
}
