//! The `impl` blocks of each trait by the outermost constructor of their
//! type, as rustc's `SimplifiedType` has them: a goal, or a block checked
//! for overlap, need only look at the blocks for types with its
//! constructor, and at those that may be for any type.

use std::sync::Arc;

use flux_hir::{FunctionId, ImplId, ItemTree, StructId, TraitId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{FloatTy, IntTy, Mutability, Signatures, Ty, TyKind};

/// The outermost constructor of a type, when it has one that no other
/// type it does not unify with shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Head {
    Int(IntTy),
    Float(FloatTy),
    Bool,
    Char,
    Str,
    Tuple(u32),
    Adt(StructId),
    Dynamic(TraitId),
    Ref(Mutability),
    RawPtr(Mutability),
    Array,
    Slice,
    FnDef(FunctionId),
    FnPtr,
    Never,
    CStr,
}

/// The constructor of `ty`, or none if it may unify with types of any:
/// a parameter, an associated type, a variable or an error.
pub fn head(ty: Ty) -> Option<Head> {
    Some(match ty.kind() {
        TyKind::Int(int) => Head::Int(int),
        TyKind::Float(float) => Head::Float(float),
        TyKind::Bool => Head::Bool,
        TyKind::Char => Head::Char,
        TyKind::Str => Head::Str,
        TyKind::Tuple(list) => Head::Tuple(list.len() as u32),
        TyKind::Adt(adt, _) => Head::Adt(adt.strukt),
        TyKind::Dynamic(d) => Head::Dynamic(d.trait_),
        TyKind::Ref(m, _) => Head::Ref(m),
        TyKind::RawPtr(m, _) => Head::RawPtr(m),
        TyKind::Array(..) => Head::Array,
        TyKind::Slice(_) => Head::Slice,
        TyKind::FnDef(f) => Head::FnDef(f.function),
        TyKind::FnPtr(_) => Head::FnPtr,
        TyKind::Never => Head::Never,
        TyKind::CStr => Head::CStr,
        // Any other kind may stand for, or unify with, any type.
        _ => return None,
    })
}

#[derive(Debug, Clone, Default)]
struct ImplIndexData {
    /// The blocks for types with each constructor, in source order.
    by_head: FxHashMap<(TraitId, Head), Vec<u32>>,
    /// The blocks that may be for any type (`impl<T> Tr for T`), or whose
    /// type did not resolve, in source order.
    blanket: FxHashMap<TraitId, Vec<u32>>,
    /// Each trait's [`ItemTree::trait_impls`] entry, for callers without
    /// the items.
    impls: FxHashMap<TraitId, Vec<ImplId>>,
    /// The parameters of those blocks bounded `?Sized`.
    maybe_unsized: FxHashSet<(ImplId, u32)>,
}

/// The `impl` blocks of each trait, as positions in its
/// [`ItemTree::trait_impls`] entry, by the constructor of their type.
///
/// Freezing shares the immutable library base in O(1) across forks; later
/// [`ImplIndex::append`] calls record only newly added impls in `delta`.
#[derive(Debug, Clone, Default)]
pub struct ImplIndex {
    base: Option<Arc<ImplIndexData>>,
    delta: Arc<ImplIndexData>,
}

impl ImplIndex {
    /// A fork for extension can discard the index even when the graph has impls.
    pub fn is_empty(&self) -> bool {
        self.delta.impls.is_empty() && self.base.as_ref().is_none_or(|base| base.impls.is_empty())
    }

    /// Indexes the `impl` blocks of every trait in `items` by the types
    /// `sigs` has for them.
    pub fn new(items: &ItemTree, sigs: &Signatures) -> ImplIndex {
        let mut index = ImplIndex::default();
        index.append(items, &sigs.impls);
        index
    }

    /// Freezes the current index into a shared base so clones are O(1).
    pub fn freeze(&mut self) {
        if self.base.is_none() {
            self.base = Some(std::mem::take(&mut self.delta));
            return;
        }
        if self.delta.impls.is_empty() && self.delta.maybe_unsized.is_empty() {
            return;
        }
        let mut merged = self.base.take().map_or_else(Default::default, |b| {
            Arc::try_unwrap(b).unwrap_or_else(|b| (*b).clone())
        });
        let delta = Arc::unwrap_or_clone(std::mem::take(&mut self.delta));
        for (k, v) in delta.by_head {
            merged.by_head.entry(k).or_default().extend(v);
        }
        for (k, v) in delta.blanket {
            merged.blanket.entry(k).or_default().extend(v);
        }
        for (k, v) in delta.impls {
            merged.impls.entry(k).or_default().extend(v);
        }
        merged.maybe_unsized.extend(delta.maybe_unsized);
        self.base = Some(Arc::new(merged));
    }

    /// Updates the index after imports or extensions append new impls and their signatures.
    pub fn append(
        &mut self,
        items: &ItemTree,
        self_types: &flux_arena::LayeredArenaMap<flux_hir::Impl, Ty>,
    ) {
        for (&t, impls) in &items.trait_impls {
            let base_len = self
                .base
                .as_ref()
                .and_then(|b| b.impls.get(&t))
                .map_or(0, Vec::len);
            let delta_len = self.delta.impls.get(&t).map_or(0, Vec::len);
            let start = base_len + delta_len;
            if start >= impls.len() {
                continue;
            }
            let delta = Arc::make_mut(&mut self.delta);
            for (offset, &imp) in impls[start..].iter().enumerate() {
                let list = match self_types.get(imp).copied().and_then(head) {
                    Some(head) => delta.by_head.entry((t, head)).or_default(),
                    None => delta.blanket.entry(t).or_default(),
                };
                list.push((start + offset) as u32);
                let params = items.impls[imp].generics.params.iter().zip(0..);
                let unsized_params = params.filter(|(param, _)| param.maybe_unsized);
                delta
                    .maybe_unsized
                    .extend(unsized_params.map(|(_, index)| (imp, index)));
            }
            delta
                .impls
                .entry(t)
                .or_default()
                .extend_from_slice(&impls[start..]);
        }
    }

    /// The `impl` blocks of `t` whose type may match `ty` with
    /// `flux_solve::traits::match_ty`, which binds only the block's
    /// parameters, in source order. Unlike [`ImplIndex::impls_for`],
    /// whose callers may also unify, a type without a constructor (a
    /// parameter, an associated type) matches only blocks for types
    /// without one, such as `impl<T> Tr for T`; an error matches all.
    pub fn matching<'s>(&'s self, items: &'s ItemTree, t: TraitId, ty: Ty) -> ImplsFor<'s> {
        let impls = items.trait_impls.get(&t).map_or(&[][..], |v| v);
        self.matching_in(SlicePair::single(impls), t, ty)
    }

    /// [`ImplIndex::matching`], from the items this was made from.
    pub fn matching_of(&self, t: TraitId, ty: Ty) -> ImplsFor<'_> {
        let base = self
            .base
            .as_ref()
            .and_then(|b| b.impls.get(&t))
            .map_or(&[][..], Vec::as_slice);
        let delta = self.delta.impls.get(&t).map_or(&[][..], Vec::as_slice);
        self.matching_in(SlicePair::new(base, delta), t, ty)
    }

    fn matching_in<'s>(&'s self, impls: SlicePair<'s, ImplId>, t: TraitId, ty: Ty) -> ImplsFor<'s> {
        match head(ty) {
            Some(head) => self.positions(impls, t, head, usize::MAX),
            None if ty != Ty::ERROR => ImplsFor {
                impls,
                some: Some(SlicePair::empty()),
                blanket: self.blanket_slices(t, usize::MAX),
                next: 0,
            },
            None => ImplsFor {
                impls,
                some: None,
                blanket: SlicePair::empty(),
                next: 0,
            },
        }
    }

    /// The `impl` blocks of `t` that may be for `ty`, as far as their
    /// outermost constructors tell, in source order.
    pub fn impls_for<'s>(&'s self, items: &'s ItemTree, t: TraitId, ty: Ty) -> ImplsFor<'s> {
        self.impls_with_head(items, t, head(ty))
    }

    /// Whether parameter `index` of `imp`, a trait's block, is `?Sized`.
    pub fn maybe_unsized(&self, imp: ImplId, index: u32) -> bool {
        self.delta.maybe_unsized.contains(&(imp, index))
            || self
                .base
                .as_ref()
                .is_some_and(|b| b.maybe_unsized.contains(&(imp, index)))
    }

    /// Whether an impl names this ADT as its outermost self type.
    pub fn has_nominal_impl(&self, trait_: TraitId, strukt: StructId) -> bool {
        let key = (trait_, Head::Adt(strukt));
        self.delta.by_head.contains_key(&key)
            || self
                .base
                .as_ref()
                .is_some_and(|b| b.by_head.contains_key(&key))
    }

    /// The `impl` blocks of `t` that may be for a type with constructor
    /// `head`, or for any type without one, in source order.
    pub fn impls_with_head<'s>(
        &'s self,
        items: &'s ItemTree,
        t: TraitId,
        head: Option<Head>,
    ) -> ImplsFor<'s> {
        let impls = items.trait_impls.get(&t).map_or(&[][..], |v| v);
        match head {
            Some(head) => self.positions(SlicePair::single(impls), t, head, usize::MAX),
            None => ImplsFor {
                impls: SlicePair::single(impls),
                some: None,
                blanket: SlicePair::empty(),
                next: 0,
            },
        }
    }

    /// The `impl` blocks of `t` before the one at `position` in its
    /// [`ItemTree::trait_impls`] entry that may be for the same types as
    /// that one, as far as their outermost constructors tell, in source
    /// order.
    pub fn earlier<'s>(
        &'s self,
        items: &'s ItemTree,
        sigs: &Signatures,
        t: TraitId,
        position: usize,
    ) -> ImplsFor<'s> {
        let impls = items.trait_impls.get(&t).map_or(&[][..], |v| v);
        match sigs.impls.get(impls[position]).copied().and_then(head) {
            Some(head) => self.positions(SlicePair::single(impls), t, head, position),
            None => ImplsFor {
                impls: SlicePair::single(&impls[..position]),
                some: None,
                blanket: SlicePair::empty(),
                next: 0,
            },
        }
    }

    fn slice_before(list: &[u32], end: usize) -> &[u32] {
        let count = list.partition_point(|&p| (p as usize) < end);
        &list[..count]
    }

    fn by_head_slices(&self, t: TraitId, head: Head, end: usize) -> SlicePair<'_, u32> {
        let base = self
            .base
            .as_ref()
            .and_then(|b| b.by_head.get(&(t, head)))
            .map_or(&[][..], |list| Self::slice_before(list, end));
        let delta = self
            .delta
            .by_head
            .get(&(t, head))
            .map_or(&[][..], |list| Self::slice_before(list, end));
        SlicePair::new(base, delta)
    }

    fn blanket_slices(&self, t: TraitId, end: usize) -> SlicePair<'_, u32> {
        let base = self
            .base
            .as_ref()
            .and_then(|b| b.blanket.get(&t))
            .map_or(&[][..], |list| Self::slice_before(list, end));
        let delta = self
            .delta
            .blanket
            .get(&t)
            .map_or(&[][..], |list| Self::slice_before(list, end));
        SlicePair::new(base, delta)
    }

    /// The blocks of `t` among `impls` for types with constructor `head`,
    /// or for any type, before `end`.
    fn positions<'s>(
        &'s self,
        impls: SlicePair<'s, ImplId>,
        t: TraitId,
        head: Head,
        end: usize,
    ) -> ImplsFor<'s> {
        ImplsFor {
            impls,
            some: Some(self.by_head_slices(t, head, end)),
            blanket: self.blanket_slices(t, end),
            next: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct SlicePair<'s, T> {
    first: &'s [T],
    second: &'s [T],
}

impl<'s, T> SlicePair<'s, T> {
    const fn empty() -> Self {
        Self {
            first: &[],
            second: &[],
        }
    }

    const fn single(slice: &'s [T]) -> Self {
        Self {
            first: slice,
            second: &[],
        }
    }

    const fn new(first: &'s [T], second: &'s [T]) -> Self {
        Self { first, second }
    }

    fn first(&self) -> Option<&'s T> {
        self.first.first().or_else(|| self.second.first())
    }

    fn advance(&mut self) {
        if !self.first.is_empty() {
            self.first = &self.first[1..];
        } else if !self.second.is_empty() {
            self.second = &self.second[1..];
        }
    }

    fn get(&self, index: usize) -> Option<&'s T> {
        if index < self.first.len() {
            self.first.get(index)
        } else {
            self.second.get(index - self.first.len())
        }
    }
}

/// The `impl` blocks [`ImplIndex::impls_for`] gives: all of `impls`
/// from `next` on, without `some`, or else those at the positions in
/// `some` and `blanket`, merged in source order.
#[derive(Clone)]
pub struct ImplsFor<'s> {
    impls: SlicePair<'s, ImplId>,
    some: Option<SlicePair<'s, u32>>,
    blanket: SlicePair<'s, u32>,
    next: usize,
}

impl Iterator for ImplsFor<'_> {
    type Item = ImplId;

    fn next(&mut self) -> Option<ImplId> {
        let position = match &mut self.some {
            None => {
                let position = self.next;
                self.next += 1;
                position
            }
            Some(some) => match (some.first(), self.blanket.first()) {
                (Some(&a), Some(&b)) if b < a => {
                    self.blanket.advance();
                    b as usize
                }
                (Some(&a), _) => {
                    some.advance();
                    a as usize
                }
                (None, Some(&b)) => {
                    self.blanket.advance();
                    b as usize
                }
                (None, None) => return None,
            },
        };
        self.impls.get(position).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flux_hir::SourceDb;
    use flux_intern::Symbol;

    #[test]
    fn dynamic_head_and_frozen_fork_preserve_impl_index_and_scopes() {
        let mut db = SourceDb::new();
        let root = db.add(
            "idx.rs",
            "trait Tr {} trait Dyn {} impl Tr for dyn Dyn {} impl Tr for bool {}",
        );
        let items = ItemTree::new(&mut db, root, Symbol::intern("idx"), false);
        let tr = items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Tr")
            .unwrap()
            .0;
        let dyn_tr = items
            .traits
            .iter()
            .find(|(_, t)| t.name.as_str() == "Dyn")
            .unwrap()
            .0;
        let mut sigs = Signatures::default();
        let dyn_ty = Ty::new(TyKind::Dynamic(crate::DynTy {
            callable: None,
            quantified: None,
            auto_traits: &[],
            trait_: dyn_tr,
            name: Symbol::intern("Dyn"),
            args: &[],
            assoc_traits: &[],
            assoc_names: &[],
            assoc_tys: &[],
        }));
        let mut impl_iter = items.impls.iter().map(|(id, _)| id);
        let dyn_impl = impl_iter.next().unwrap();
        let bool_impl = impl_iter.next().unwrap();
        sigs.impls.insert(dyn_impl, dyn_ty);
        sigs.impls.insert(bool_impl, Ty::BOOL);
        sigs.impl_index = ImplIndex::new(&items, &sigs);
        sigs.traits_in_scope = crate::in_scope::TraitsInScope::new(&items);

        // `Head::Dynamic(dyn_tr)` indexes `impl Tr for dyn Dyn` outside `blanket`.
        assert_eq!(head(dyn_ty), Some(Head::Dynamic(dyn_tr)));
        let param_matches: Vec<_> = sigs
            .impl_index
            .matching(&items, tr, Ty::param(0, Symbol::intern("T")))
            .collect();
        assert!(
            param_matches.is_empty(),
            "dyn impl must not land in blanket"
        );
        let dyn_matches: Vec<_> = sigs.impl_index.matching(&items, tr, dyn_ty).collect();
        assert_eq!(dyn_matches, vec![dyn_impl]);

        // Freezing and forking preserves both indexes.
        sigs.freeze();
        let forked = sigs.fork_for_extension();
        assert_eq!(
            forked
                .impl_index
                .matching(&items, tr, dyn_ty)
                .collect::<Vec<_>>(),
            vec![dyn_impl]
        );
        assert_eq!(
            forked
                .impl_index
                .matching_of(tr, Ty::BOOL)
                .collect::<Vec<_>>(),
            vec![bool_impl]
        );
        let root_mod = items.crates[items.main_crate().0 as usize].root;
        assert!(forked.traits_in_scope.get(root_mod).contains(&tr));
    }
}
