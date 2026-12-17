//! The types of what values of a type hold: tuples' elements, structs'
//! fields and enums' variants' fields, with the associated types they
//! name normalized where their arguments make them known.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use flux_hir::{ImplId, StructId, TraitId};
use rustc_hash::FxHashMap;

use crate::metadata::Metadata;
use crate::traits::{MAY_HOLD_RECURSION_LIMIT, TYPE_RECURSION_LIMIT};
use crate::{ClosureArgs, Mutability, Predicate, Signatures, Ty, TyKind, max_param, traits, ty};

/// The types of the fields of `ty`, a tuple or struct; none for an
/// enum, whose fields are its variants'.
pub fn fields(sigs: &Signatures, ty: Ty) -> Option<&'static [Ty]> {
    match ty.kind() {
        TyKind::Tuple(elements) => Some(elements),
        TyKind::Adt(adt, _) if sigs.is_enum(adt.strukt) => None,
        TyKind::Adt(adt, args) => Some(adt_field_types(sigs, ty, adt.strukt, args)),
        TyKind::Closure(_, args) => Some(ClosureArgs::split(args).upvar_types()),
        _ => None,
    }
}

/// The types of the fields of variant `variant` of `ty`, an enum, or
/// of `ty` itself, a struct or tuple, for variant 0.
pub fn variant_fields(sigs: &Signatures, ty: Ty, variant: u32) -> Option<&'static [Ty]> {
    match ty.kind() {
        TyKind::Adt(adt, args) if sigs.is_enum(adt.strukt) => {
            let range = variant_range(sigs, adt.strukt, variant)?;
            Some(&adt_field_types(sigs, ty, adt.strukt, args)[range])
        }
        _ => fields(sigs, ty),
    }
}

fn variant_range(
    sigs: &Signatures,
    strukt: StructId,
    variant: u32,
) -> Option<std::ops::Range<usize>> {
    let starts = &sigs.variant_starts[strukt];
    let start = *starts.get(variant as usize)? as usize;
    let end = *starts.get(variant as usize + 1)? as usize;
    Some(start..end)
}

/// Substitute a variant's field types for a caller that will normalize
/// associated projections with its own bounds.
pub fn substituted_variant_fields(
    sigs: &Signatures,
    ty: Ty,
    variant: u32,
) -> Option<&'static [Ty]> {
    let TyKind::Adt(adt, args) = ty.kind() else {
        return fields(sigs, ty);
    };
    let mut fields = sigs.structs[adt.strukt];
    if sigs.is_enum(adt.strukt) {
        fields = &fields[variant_range(sigs, adt.strukt, variant)?];
    }
    Some(if args.is_empty() {
        fields
    } else {
        ty::map_list(fields, |field| field.subst(args))
    })
}

/// The types of everything a value of `ty` may hold directly: a
/// tuple's elements, a struct's fields, every variant's fields of an
/// enum.
pub fn contents(sigs: &Signatures, ty: Ty) -> Option<&'static [Ty]> {
    match ty.kind() {
        TyKind::Tuple(elements) => Some(elements),
        TyKind::Adt(adt, args) => Some(adt_field_types(sigs, ty, adt.strukt, args)),
        TyKind::Closure(_, args) => Some(ClosureArgs::split(args).upvar_types()),
        _ => None,
    }
}

/// The variants of `ty`, an enum, by their fields' types.
pub fn variants(sigs: &Signatures, ty: Ty) -> Option<Vec<&'static [Ty]>> {
    let TyKind::Adt(adt, _) = ty.kind() else {
        return None;
    };
    let count = sigs.variant_starts.get(adt.strukt)?.len() - 1;
    (0..count as u32)
        .map(|v| variant_fields(sigs, ty, v))
        .collect()
}

/// The field types of the structs and enums asked for so far, by type,
/// for one set of signatures, while a [`FieldTypesScope`] is active.
struct Remembered {
    /// Identifies the signatures; never dereferenced.
    sigs: *const Signatures,
    fields: RefCell<FxHashMap<Ty, &'static [Ty]>>,
}

struct ScopeEntry {
    id: usize,
    cache: Rc<Remembered>,
}

#[derive(Default)]
struct Scopes {
    next: usize,
    entries: Vec<ScopeEntry>,
}

thread_local! {
    static SCOPES: RefCell<Scopes> = RefCell::new(Scopes::default());
}

/// Keeps the field types that [`fields`], [`variant_fields`] and
/// [`contents`] compute for one set of signatures on this thread until
/// dropped. Scopes are thread-local and can be dropped in any order.
pub struct FieldTypesScope<'a> {
    id: usize,
    _sigs: PhantomData<(&'a Signatures, *const ())>,
}

/// Remembers the field types of the structs and enums asked for with
/// `sigs` until the scope drops: for the phases after type checking,
/// whose signatures are final. The scope borrows `sigs`, so they cannot
/// change while it is active.
pub fn remember_field_types(sigs: &Signatures) -> FieldTypesScope<'_> {
    let id = SCOPES.with_borrow_mut(|scopes| {
        scopes.next = scopes
            .next
            .checked_add(1)
            .expect("field types scope id overflow");
        let id = scopes.next;
        let cache = match scopes
            .entries
            .last()
            .filter(|entry| std::ptr::eq(entry.cache.sigs, sigs))
        {
            Some(entry) => Rc::clone(&entry.cache),
            None => Rc::new(Remembered {
                sigs,
                fields: RefCell::new(FxHashMap::default()),
            }),
        };
        scopes.entries.push(ScopeEntry { id, cache });
        id
    });
    FieldTypesScope {
        id,
        _sigs: PhantomData,
    }
}

impl Drop for FieldTypesScope<'_> {
    fn drop(&mut self) {
        SCOPES.with_borrow_mut(|scopes| {
            if let Some(index) = scopes.entries.iter().position(|entry| entry.id == self.id) {
                scopes.entries.remove(index);
            }
        });
    }
}

/// [`field_types`] of `ty`, `strukt` with arguments `args`, remembered
/// while a scope for `sigs` is active.
fn adt_field_types(sigs: &Signatures, ty: Ty, strukt: StructId, args: &[Ty]) -> &'static [Ty] {
    let active = SCOPES.with_borrow(|scopes| {
        scopes
            .entries
            .last()
            .filter(|entry| std::ptr::eq(entry.cache.sigs, sigs))
            .map(|entry| (entry.id, Rc::clone(&entry.cache)))
    });
    if let Some((_, ref cache)) = active
        && let Some(&found) = cache.fields.borrow().get(&ty)
    {
        return found;
    }
    let computed = field_types(sigs, strukt, args);
    if let Some((id, cache)) = active
        && SCOPES.with_borrow(|scopes| scopes.entries.last().is_some_and(|e| e.id == id))
    {
        cache.fields.borrow_mut().insert(ty, computed);
    }
    computed
}

/// The types of the fields of `strukt` with generic arguments `args`,
/// with the associated types they name (`T::Out`) normalized where
/// `args` make them known.
pub fn field_types(sigs: &Signatures, strukt: StructId, args: &[Ty]) -> &'static [Ty] {
    let fields = sigs.structs[strukt];
    let fields = if args.is_empty() {
        fields
    } else {
        ty::map_list(fields, |t| t.subst(args))
    };
    if !fields.iter().any(|f| f.has_aliases()) {
        return fields;
    }
    let mut normalizer = FieldNormalizer {
        sigs,
        done: FxHashMap::default(),
        active: Vec::new(),
        cut: false,
    };
    ty::map_list(fields, |f| normalizer.go(f, 0))
}

/// The generic arguments of `imp`, a block of `trait_`, for which its
/// header is `args` (the trait's `Self` and arguments), as far as the
/// header has them.
fn match_header(
    sigs: &Signatures,
    imp: ImplId,
    trait_: TraitId,
    args: &[Ty],
) -> Option<Vec<Option<Ty>>> {
    let trait_ref = sigs.impl_traits.get(imp).filter(|t| t.trait_ == trait_)?;
    // Every parameter of a trait's block is in its header, but those
    // only its bounds' associated types decide.
    let header = std::iter::once(sigs.impls[imp]).chain(trait_ref.args.iter().copied());
    let mut count = header.clone().map(max_param).max().unwrap_or(0);
    if let Some(projections) = sigs.impl_projections.get(imp) {
        for p in projections {
            count = count
                .max(max_param(p.ty))
                .max(max_param(Ty::alias(p.alias)));
        }
    }
    if let Some(predicates) = sigs.impl_predicates.get(imp) {
        for p in predicates {
            count = count.max(max_param(p.self_ty));
            for &a in p.trait_ref.args {
                count = count.max(max_param(a));
            }
        }
    }
    let count = count as usize;
    let mut short = [None; 8];
    let mut long = Vec::new();
    let binds = if count <= short.len() {
        &mut short[..count]
    } else {
        long.resize(count, None);
        &mut long[..]
    };
    let matches = header
        .zip(args)
        .all(|(x, &y)| traits::match_ty(x, y, binds));
    // Its parameters are `Sized` unless bounded `?Sized`.
    let sized = |(bind, index): (&Option<Ty>, u32)| {
        !bind.is_some_and(|ty| sigs.is_unsized(ty)) || sigs.impl_index.maybe_unsized(imp, index)
    };
    (matches && binds.iter().zip(0..).all(sized)).then(|| binds.to_vec())
}

/// Replaces the associated types of known types in one item's fields by
/// what their traits' `impl` blocks say, as [`traits::normalize`] does,
/// without the items, which those who ask for fields do not have.
struct FieldNormalizer<'a> {
    sigs: &'a Signatures,
    /// What the types met so far normalize to.
    done: FxHashMap<Ty, Ty>,
    /// The types being normalized.
    active: Vec<Ty>,
    /// Whether a cycle or depth limit cut occurred within the current frame.
    cut: bool,
}

impl FieldNormalizer<'_> {
    fn bind_output_params(&mut self, imp: ImplId, binds: &mut Vec<Option<Ty>>, depth: u32) {
        let projections = self.sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        if projections.is_empty() || binds.iter().all(Option::is_some) {
            return;
        }
        let mut progress = true;
        while progress && binds.iter().any(Option::is_none) {
            progress = false;
            for p in projections {
                let known: Vec<Ty> = binds.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
                let projected = Ty::alias(p.alias).subst(&known);
                if projected.has_error() || projected.has_infer() {
                    continue;
                }
                let ty = self.go(projected, depth);
                if ty.has_error() || matches!(ty.kind(), TyKind::Alias(_)) {
                    continue;
                }
                let mut found = binds.clone();
                if traits::match_ty(p.ty, ty, &mut found) && found != *binds {
                    *binds = found;
                    progress = true;
                }
            }
        }
    }

    /// Whether the bounds of `imp`, with generic arguments `binds`, hold:
    /// `Some(true)` if they surely do, `Some(false)` if they may (on
    /// parameters, or on types with the compiler's own impls, which only
    /// the items know), `None` if one does not.
    fn bounds_hold(&mut self, imp: ImplId, binds: &[Option<Ty>], depth: u32) -> Option<bool> {
        let sigs = self.sigs;
        // Reject unbound or error-tainted impl parameters rather than letting
        // `Ty::ERROR` silently satisfy predicates or equalities.
        if binds.iter().any(|b| b.is_none_or(Ty::has_error)) {
            return None;
        }
        let known: Vec<Ty> = binds.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
        let mut definite = true;
        // Check implicit `Sized` bounds of the impl's parameters.
        for (index, &ty) in known.iter().enumerate() {
            if sigs.impl_index.maybe_unsized(imp, index as u32) {
                continue;
            }
            let tail = self.go(sigs.structural_tail(ty), depth + 1);
            match sigs.metadata(tail) {
                Metadata::Thin => {}
                Metadata::Generic(_) => definite = false,
                Metadata::Length | Metadata::VTable => return None,
            }
        }
        let preds = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
        let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
        if preds.is_empty() && projections.is_empty() {
            return Some(definite);
        }
        for p in preds {
            let p = p.subst(&known);
            definite &= self.may_hold(p, depth + 1)?;
        }
        for p in projections {
            let p = p.subst(&known);
            if p.is_tautology() {
                continue;
            }
            if p.ty.has_error() || Ty::alias(p.alias).has_error() {
                return None;
            }
            let actual = self.go(Ty::alias(p.alias), depth + 1);
            let expected = self.go(p.ty, depth + 1);
            if actual.has_error() || expected.has_error() {
                return None;
            }
            if actual == expected || crate::fn_regions::same_shape(actual, expected) {
                continue;
            }
            if !flux_ty_ir::overlap(actual, expected) {
                return None;
            }
            definite = false;
        }
        Some(definite)
    }

    /// Whether `p` holds, as [`Self::bounds_hold`] says: surely only if
    /// an `impl` block whose bounds surely hold is for its types; perhaps
    /// for parameters, which bounds in scope may say implement it, and
    /// types with the compiler's own impls (arrays, closures, functions,
    /// references' `Copy`), which only the items know; not at all if no
    /// block may be for its types.
    fn may_hold(&mut self, p: Predicate, depth: u32) -> Option<bool> {
        let sigs = self.sigs;
        let rigid = |t: Ty| {
            matches!(
                t.kind(),
                TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Infer(_)
            )
        };
        // A bound can name associated types that other bounds introduced
        // (`UInt<U, <N as GetBit<I>>::Output>: Cmp<D>`). No block's header
        // matches one, so find what they are first.
        let mut known = |ty: Ty| {
            if ty.has_params() || ty.has_infer() {
                ty
            } else {
                self.go(ty, depth + 1)
            }
        };
        let p = Predicate {
            self_ty: known(p.self_ty),
            trait_ref: flux_ty_ir::TraitRef {
                args: ty::map_list(p.trait_ref.args, known),
                ..p.trait_ref
            },
        };
        if p.self_ty.has_error() || p.trait_ref.args.iter().any(|ty| ty.has_error()) {
            return None;
        }
        if Some(p.trait_ref.trait_) == sigs.builtins.sized {
            let tail = self.go(sigs.structural_tail(p.self_ty), depth + 1);
            return match sigs.metadata(tail) {
                Metadata::Thin => Some(true),
                Metadata::Generic(_) => Some(false),
                Metadata::Length | Metadata::VTable => None,
            };
        }
        if rigid(p.self_ty) || depth > MAY_HOLD_RECURSION_LIMIT {
            return Some(false);
        }
        // A trait object implements its trait and supertraits, with no
        // `impl` block (`dyn Iterator<Item = u8>: Iterator`).
        if let TyKind::Dynamic(d) = p.self_ty.kind()
            && traits::dyn_bounds(sigs, p.self_ty, d).contains(&p)
        {
            return Some(true);
        }
        if matches!(
            p.self_ty.kind(),
            TyKind::Array(..)
                | TyKind::Closure(..)
                | TyKind::FnDef(_)
                | TyKind::FnPtr(_)
                | TyKind::Ref(Mutability::Not, _)
                | TyKind::Never
        ) {
            return Some(false);
        }
        let mut args = vec![p.self_ty];
        args.extend_from_slice(p.trait_ref.args);
        let mut found = None;
        for imp in sigs.impl_index.matching_of(p.trait_ref.trait_, p.self_ty) {
            let Some(mut binds) = match_header(sigs, imp, p.trait_ref.trait_, &args) else {
                continue;
            };
            self.bind_output_params(imp, &mut binds, depth + 1);
            match self.bounds_hold(imp, &binds, depth) {
                Some(true) => return Some(true),
                Some(false) => found = Some(false),
                None => {}
            }
        }
        // Structural auto traits need not have a written impl. This query only
        // selects a field projection's candidate; it cannot disprove such a bound
        // from the absence of explicit blocks. The trait solver checks the bound.
        if found.is_none() && sigs.builtins.auto_traits.contains(&p.trait_ref.trait_) {
            return Some(false);
        }
        if found.is_none() && p.trait_ref.args.iter().any(|&a| rigid(a)) {
            return Some(false);
        }
        found
    }

    /// `ty` with each associated type of known types replaced by what
    /// their trait's `impl` block for them says it is.
    fn go(&mut self, ty: Ty, depth: u32) -> Ty {
        if !ty.has_aliases() {
            return ty;
        }
        if depth > TYPE_RECURSION_LIMIT || self.active.contains(&ty) {
            self.cut = true;
            return ty;
        }
        if let Some(&done) = self.done.get(&ty) {
            return done;
        }
        let outer_cut = std::mem::replace(&mut self.cut, false);
        self.active.push(ty);
        let normalized = self.normalize(ty, depth + 1);
        self.active.pop();
        if !self.cut {
            self.done.insert(ty, normalized);
        }
        self.cut |= outer_cut;
        normalized
    }

    fn normalize(&mut self, ty: Ty, depth: u32) -> Ty {
        let sigs = self.sigs;
        match ty.kind() {
            TyKind::Alias(alias) => 'alias: {
                let alias = alias.map_args(|t| self.go(t, depth));
                let args = alias.args;
                // What a closure or function returns: `FnOnce`'s `Output`.
                if Some(alias.trait_) == sigs.builtins.fn_once {
                    if let Some(sig) = args[0].fn_sig()
                        && !sig.is_unsafe
                        && !sig.is_variadic
                        && sig.abi == flux_hir::Abi::Rust
                        && !matches!(
                            args[0].kind(),
                            TyKind::FnDef(def) if sigs.builtins.has_target_features(def.function)
                        )
                    {
                        break 'alias self.go(sig.ret(), depth);
                    }
                    if let TyKind::Closure(_, closure) = args[0].kind() {
                        break 'alias self.go(ClosureArgs::split(closure).ret(), depth);
                    }
                }
                // What a trait object says its trait's and supertraits'
                // associated types are (`dyn Iterator<Item = u8>`), and
                // what their traits imply.
                if let TyKind::Dynamic(d) = args[0].kind() {
                    let bounds = traits::dyn_bounds(sigs, args[0], d);
                    if bounds.iter().any(|p| {
                        p.trait_ref.trait_ == alias.trait_ && p.trait_ref.args == &args[1..]
                    }) && let Some(t) = d.assoc_for(alias.trait_, alias.name)
                    {
                        break 'alias self.go(t, depth);
                    }
                    if let Some(p) = traits::implied_projections(sigs, &bounds)
                        .into_iter()
                        .find(|p| p.alias == alias)
                    {
                        break 'alias self.go(p.ty, depth);
                    }
                }
                if let TyKind::Opaque(opaque) = args[0].kind() {
                    if let Some(p) = traits::opaque_projections(sigs, opaque)
                        .into_iter()
                        .find(|p| p.alias == alias)
                    {
                        break 'alias self.go(p.ty, depth);
                    }
                    if traits::opaque_bounds(sigs, opaque).contains(&traits::alias_predicate(alias))
                    {
                        break 'alias Ty::alias(alias);
                    }
                }
                // The one block whose header matches and whose bounds can
                // hold, as [`traits::select_impl`] picks it: one whose
                // bounds surely hold, else, for a type whose shape picks
                // it, the only one whose bounds may (on parameters).
                let mut judged = Vec::new();
                for imp in sigs.impl_index.matching_of(alias.trait_, args[0]) {
                    let Some(mut binds) = match_header(sigs, imp, alias.trait_, args) else {
                        continue;
                    };
                    self.bind_output_params(imp, &mut binds, depth);
                    let Some(definite) = self.bounds_hold(imp, &binds, 0) else {
                        continue;
                    };
                    judged.push((imp, binds, definite));
                }
                let rigid = matches!(
                    args[0].kind(),
                    TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Infer(_)
                );
                // Two headers can differ only in lifetimes (`fn(&'static u8)`
                // and `for<'a> fn(&'a u8)`): then the type's own decides.
                if judged.len() > 1 {
                    let exact = |(imp, binds, _): &(ImplId, Vec<Option<Ty>>, bool)| {
                        let known: Vec<Ty> = binds.iter().map(|b| b.unwrap_or(Ty::ERROR)).collect();
                        std::iter::once(&sigs.impls[*imp])
                            .chain(sigs.impl_traits[*imp].args)
                            .zip(args)
                            .all(|(header, &arg)| header.subst(&known) == arg)
                    };
                    if judged.iter().filter(|j| exact(j)).count() == 1 {
                        judged.retain(exact);
                    }
                }
                let definite = judged.iter().filter(|j| j.2).count();
                let chosen = match (definite, judged.len()) {
                    (1, _) => judged.into_iter().find(|j| j.2),
                    (0, 1) if !rigid => judged.into_iter().next(),
                    _ => None,
                };
                if let Some((imp, mut binds, _)) = chosen
                    && let Some(t) = traits::impl_type(sigs, imp, alias.name)
                {
                    let rhs_owner_params = sigs
                        .impl_families
                        .get(imp)
                        .and_then(|families| families.iter().find(|(name, _)| *name == alias.name))
                        .map_or_else(|| max_param(t), |(_, family)| family.owner_params)
                        as usize;
                    if binds.len() < rhs_owner_params {
                        binds.resize(rhs_owner_params, None);
                        self.bind_output_params(imp, &mut binds, depth);
                    }
                    if binds.iter().all(|b| b.is_some_and(|ty| !ty.has_error())) {
                        let binds: Vec<Ty> = binds.into_iter().flatten().collect();
                        if let Some(t) = traits::instantiate_impl_type(sigs, imp, alias, &binds) {
                            break 'alias self.go(t, depth);
                        }
                    }
                }
                Ty::alias(alias)
            }
            TyKind::Array(t, len) => Ty::array_of(self.go(t, depth), len),
            _ => ty.map_children(|t| self.go(t, depth)),
        }
    }
}

/// The array and slice element types at matching structural tails.
/// Prefix fields must be unchanged by this built-in unsizing coercion.
pub fn array_unsize(sigs: &Signatures, from: Ty, to: Ty) -> Option<(Ty, Ty)> {
    let mut pair = (from, to);
    for _ in 0..256 {
        match (pair.0.kind(), pair.1.kind()) {
            (TyKind::Array(a, _), TyKind::Slice(b)) => return Some((a, b)),
            (TyKind::Adt(a, _), TyKind::Adt(b, _)) if a == b => {
                let (from, to) = (fields(sigs, pair.0)?, fields(sigs, pair.1)?);
                let last = from.len().checked_sub(1)?;
                if from.len() != to.len() || from[..last] != to[..last] {
                    return None;
                }
                pair = (from[last], to[last]);
            }
            _ => return None,
        }
    }
    None
}

/// The concrete and object tails of structural object unsizing. Every prefix
/// field keeps its type; only the substituted final field may change.
pub fn object_unsize(sigs: &Signatures, mut from: Ty, mut to: Ty) -> Option<(Ty, Ty)> {
    for _ in 0..256 {
        if to.is_dyn() {
            return Some((from, to));
        }
        match (from.kind(), to.kind()) {
            (TyKind::Adt(a, _), TyKind::Adt(b, _)) if a == b => {
                let (source, target) = (fields(sigs, from)?, fields(sigs, to)?);
                let last = source.len().checked_sub(1)?;
                if source.len() != target.len() || source[..last] != target[..last] {
                    return None;
                }
                from = source[last];
                to = target[last];
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use flux_hir::{Abi, ItemTree, SourceDb};
    use flux_intern::Symbol;
    use flux_ty_ir::{DynTy, FnSigTy, TraitRef};

    #[test]
    fn field_types_scope_allows_non_lifo_drops() {
        let strukt = StructId::from_raw(0);
        let mut first = Signatures::default();
        first.structs.insert(strukt, Ty::list(&[Ty::BOOL]));
        let mut second = Signatures::default();
        second.structs.insert(strukt, Ty::list(&[Ty::CHAR]));
        let ty = Ty::adt(strukt, Symbol::intern("S"), &[]);

        let outer = remember_field_types(&first);
        assert_eq!(fields(&first, ty), Some(Ty::list(&[Ty::BOOL])));
        let inner = remember_field_types(&second);
        assert_eq!(fields(&second, ty), Some(Ty::list(&[Ty::CHAR])));
        drop(outer);
        first.structs.insert(strukt, Ty::list(&[Ty::UNIT]));
        drop(inner);
        assert_eq!(fields(&first, ty), Some(Ty::list(&[Ty::UNIT])));
    }

    #[test]
    fn field_normalizer_handles_sized_dyn_opaque_and_extern_abi() {
        let mut db = SourceDb::new();
        let root = db.add(
            "fnorm.rs",
            r#"
            #[lang = "sized"] trait Sized {}
            #[lang = "fn_once"] trait FnOnce<Args> { type Output; }
            trait Sup1 { type Item; }
            trait Sup2 { type Item; }
            trait Comb: Sup1 + Sup2 {}
            struct Holder<T>(T);
            "#,
        );
        let items = ItemTree::new(&mut db, root, Symbol::intern("fnorm"), true);
        let sized = items.lang_traits[&flux_intern::sym::sized];
        let fn_once = items.lang_traits[&Symbol::intern("fn_once")];
        let sup1 = items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Sup1")
            .unwrap()
            .0;
        let sup2 = items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Sup2")
            .unwrap()
            .0;
        let comb = items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Comb")
            .unwrap()
            .0;
        let mut sigs = Signatures {
            builtins: flux_ty_ir::Builtins::of(&items),
            ..Default::default()
        };
        sigs.traits.insert(
            comb,
            flux_ty_ir::TraitSig {
                supertraits: Box::new([
                    TraitRef {
                        trait_: sup1,
                        name: Symbol::intern("Sup1"),
                        args: &[],
                    },
                    TraitRef {
                        trait_: sup2,
                        name: Symbol::intern("Sup2"),
                        args: &[],
                    },
                ]),
                ..Default::default()
            },
        );
        let sized_ref = TraitRef {
            trait_: sized,
            name: Symbol::intern("Sized"),
            args: &[],
        };
        let mut norm = FieldNormalizer {
            sigs: &sigs,
            done: FxHashMap::default(),
            active: Vec::new(),
            cut: false,
        };
        // `str: Sized` is refuted (`None`), `Param: Sized` is non-definite (`Some(false)`),
        // `bool: Sized` is definite (`Some(true)`).
        assert_eq!(norm.may_hold(sized_ref.with_self(Ty::STR), 0), None);
        assert_eq!(
            norm.may_hold(sized_ref.with_self(Ty::param(0, Symbol::intern("T"))), 0),
            Some(false)
        );
        assert_eq!(norm.may_hold(sized_ref.with_self(Ty::BOOL), 0), Some(true));

        // Same-named associated types on supertraits are disambiguated by owning `TraitId`.
        let item = Symbol::intern("Item");
        let dyn_ty = Ty::new(TyKind::Dynamic(DynTy {
            callable: None,
            quantified: None,
            auto_traits: &[],
            trait_: comb,
            name: Symbol::intern("Comb"),
            args: &[],
            assoc_traits: flux_ty_ir::trait_id_list(&[sup1, sup2]),
            assoc_names: flux_ty_ir::symbol_list(&[item, item]),
            assoc_tys: Ty::list(&[Ty::BOOL, Ty::CHAR]),
        }));
        let alias1 = Ty::alias(traits::alias_of(
            &items,
            TraitRef {
                trait_: sup1,
                name: Symbol::intern("Sup1"),
                args: &[],
            },
            dyn_ty,
            item,
        ));
        let alias2 = Ty::alias(traits::alias_of(
            &items,
            TraitRef {
                trait_: sup2,
                name: Symbol::intern("Sup2"),
                args: &[],
            },
            dyn_ty,
            item,
        ));
        assert_eq!(norm.go(alias1, 0), Ty::BOOL);
        assert_eq!(norm.go(alias2, 0), Ty::CHAR);

        // `extern "C" fn() -> bool` does NOT implement `FnOnce`, so its `Output` must not normalize.
        let c_fn = Ty::new(TyKind::FnPtr(FnSigTy {
            abi: Abi::C,
            ..FnSigTy::new(&[], Ty::BOOL, false)
        }));
        let c_out = Ty::alias(traits::alias_of(
            &items,
            TraitRef {
                trait_: fn_once,
                name: Symbol::intern("FnOnce"),
                args: Ty::list(&[Ty::UNIT]),
            },
            c_fn,
            Symbol::intern("Output"),
        ));
        assert_eq!(norm.go(c_out, 0), c_out);

        // Normalization descends into `Dynamic` and `Opaque` containers.
        let opaque = Ty::opaque(flux_ty_ir::OpaqueTy {
            function: flux_hir::FunctionId::from_raw(0),
            index: 0,
            name: Symbol::intern("impl Tr"),
            args: Ty::list(&[alias1]),
            lifetimes: 0,
        });
        assert_eq!(
            norm.go(opaque, 0),
            Ty::opaque(flux_ty_ir::OpaqueTy {
                function: flux_hir::FunctionId::from_raw(0),
                index: 0,
                name: Symbol::intern("impl Tr"),
                args: Ty::list(&[Ty::BOOL]),
                lifetimes: 0,
            })
        );
    }
}
