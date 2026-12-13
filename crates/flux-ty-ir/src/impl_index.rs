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

/// The `impl` blocks of each trait, as positions in its
/// [`ItemTree::trait_impls`] entry, by the constructor of their type.
#[derive(Debug, Clone, Default)]
pub struct ImplIndex(Arc<ImplRows>);

#[derive(Debug, Clone, Default)]
struct ImplRows {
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

impl ImplIndex {
    /// A fork for extension can discard the index even when the graph has impls.
    pub fn is_empty(&self) -> bool {
        self.0.impls.is_empty()
    }

    /// Indexes the `impl` blocks of every trait in `items` by the types
    /// `sigs` has for them.
    pub fn new(items: &ItemTree, sigs: &Signatures) -> ImplIndex {
        let mut index = ImplIndex::default();
        index.append(items, &sigs.impls);
        index
    }

    /// Updates the index after imports append new impls and their signatures.
    pub(crate) fn append(
        &mut self,
        items: &ItemTree,
        self_types: &flux_arena::LayeredArenaMap<flux_hir::Impl, Ty>,
    ) {
        let rows = Arc::make_mut(&mut self.0);
        for (&t, impls) in &items.trait_impls {
            let indexed = rows.impls.entry(t).or_default();
            let start = indexed.len();
            for (offset, &imp) in impls[start..].iter().enumerate() {
                let list = match self_types.get(imp).copied().and_then(head) {
                    Some(head) => rows.by_head.entry((t, head)).or_default(),
                    None => rows.blanket.entry(t).or_default(),
                };
                list.push((start + offset) as u32);
                let params = items.impls[imp].generics.params.iter().zip(0..);
                let unsized_params = params.filter(|(param, _)| param.maybe_unsized);
                rows.maybe_unsized
                    .extend(unsized_params.map(|(_, index)| (imp, index)));
            }
            indexed.extend_from_slice(&impls[start..]);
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
        self.matching_in(impls, t, ty)
    }

    /// [`ImplIndex::matching`], from the items this was made from.
    pub fn matching_of(&self, t: TraitId, ty: Ty) -> ImplsFor<'_> {
        let impls = self.0.impls.get(&t).map_or(&[][..], Vec::as_slice);
        self.matching_in(impls, t, ty)
    }

    fn matching_in<'s>(&'s self, impls: &'s [ImplId], t: TraitId, ty: Ty) -> ImplsFor<'s> {
        match head(ty) {
            Some(head) => self.positions(impls, t, head, usize::MAX),
            None if ty != Ty::ERROR => ImplsFor {
                impls,
                some: Some(&[]),
                blanket: self.0.blanket.get(&t).map_or(&[][..], |v| v),
                next: 0,
            },
            None => ImplsFor {
                impls,
                some: None,
                blanket: &[],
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
        self.0.maybe_unsized.contains(&(imp, index))
    }

    /// Whether an impl names this ADT as its outermost self type.
    pub fn has_nominal_impl(&self, trait_: TraitId, strukt: StructId) -> bool {
        self.0.by_head.contains_key(&(trait_, Head::Adt(strukt)))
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
            Some(head) => self.positions(impls, t, head, usize::MAX),
            None => ImplsFor {
                impls,
                some: None,
                blanket: &[],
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
            Some(head) => self.positions(impls, t, head, position),
            None => ImplsFor {
                impls: &impls[..position],
                some: None,
                blanket: &[],
                next: 0,
            },
        }
    }

    /// The blocks of `t` among `impls` for types with constructor `head`,
    /// or for any type, before `end`.
    fn positions<'s>(
        &'s self,
        impls: &'s [ImplId],
        t: TraitId,
        head: Head,
        end: usize,
    ) -> ImplsFor<'s> {
        let before = |list: &'s Vec<u32>| {
            let count = list.partition_point(|&p| (p as usize) < end);
            &list[..count]
        };
        ImplsFor {
            impls,
            some: Some(self.0.by_head.get(&(t, head)).map_or(&[][..], before)),
            blanket: self.0.blanket.get(&t).map_or(&[][..], before),
            next: 0,
        }
    }
}

/// The `impl` blocks [`ImplIndex::impls_for`] gives: all of `impls`
/// from `next` on, without `some`, or else those at the positions in
/// `some` and `blanket`, merged in source order.
#[derive(Clone)]
pub struct ImplsFor<'s> {
    impls: &'s [ImplId],
    some: Option<&'s [u32]>,
    blanket: &'s [u32],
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
                    self.blanket = &self.blanket[1..];
                    b as usize
                }
                (Some(&a), _) => {
                    *some = &some[1..];
                    a as usize
                }
                (None, Some(&b)) => {
                    self.blanket = &self.blanket[1..];
                    b as usize
                }
                (None, None) => return None,
            },
        };
        self.impls.get(position).copied()
    }
}
