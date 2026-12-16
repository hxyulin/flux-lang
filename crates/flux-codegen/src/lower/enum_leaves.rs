//! The leaves of an enum held in variables, and what loads and stores of one
//! make of them.
//!
//! Only one variant of an enum means anything at a time, so the variants share
//! leaves where their types agree: a `Result<(u64, u32), u32>` is its
//! discriminant, a `u64` and a `u32`. Each variant keeps its own leaves next
//! to each other, in field order. Where shared leaves also lie at one offset
//! in memory, as they do for most enums, a load reads them once, and a store
//! writes each leaf at its offset whatever the variant: the bytes a variant
//! does not use are padding to it.

use std::rc::Rc;

use super::*;

/// The leaves of `ty`, an enum with these variants, after its discriminant:
/// where each variant's begin, and the types of all.
pub(super) fn share(
    sigs: &Signatures,
    variants: &[&'static [Ty]],
) -> (SmallVec<[usize; 4]>, TypeLeaves) {
    let own: SmallVec<[TypeLeaves; 4]> = variants
        .iter()
        .map(|fields| {
            let mut own = TypeLeaves::new();
            for &field in *fields {
                leaves(sigs, field, &mut own);
            }
            own
        })
        .collect();
    let mut longest_first: SmallVec<[usize; 4]> = (0..own.len()).collect();
    longest_first.sort_by_key(|&v| std::cmp::Reverse(own[v].len()));
    let mut starts = smallvec![0; own.len()];
    let mut shared = TypeLeaves::new();
    for v in longest_first {
        let start = (0..=shared.len())
            .find(|&start| {
                let there = shared[start..].iter();
                own[v]
                    .iter()
                    .zip(there)
                    .all(|(&a, &b)| keel_type(a) == keel_type(b))
            })
            .expect("leaves fit after all others");
        starts[v] = start;
        let common = (shared.len() - start).min(own[v].len());
        shared.extend_from_slice(&own[v][common..]);
    }
    (starts, shared)
}

/// What a leaf of a variant is in memory. Equal ones at one offset are equal
/// values.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stored {
    Scalar(Type),
    /// Leaf `.1` of an enum inside this one.
    Enum(Ty, u32),
}

type Entry = (u64, Stored);

/// What the variants that use one leaf have there, each with its variants.
type Uses = SmallVec<[(Entry, SmallVec<[u32; 4]>); 1]>;

/// The leaves between two offsets, written together.
struct Part {
    leaf: usize,
    offset: u64,
    end: u64,
    stored: Stored,
}

/// How the leaves of an enum, after its discriminant, lie in memory.
pub(super) struct Plan {
    /// For each leaf, what the variants that use it have there.
    entries: Vec<Uses>,
    /// Each leaf at the one offset it has in every variant that uses it, if
    /// none of them overlap.
    parts: Option<Vec<Part>>,
}

impl Lower<'_, '_, '_> {
    fn enum_plan(&mut self, ty: Ty, variants: &[&'static [Ty]]) -> Rc<Plan> {
        if let Some(plan) = self.ctx.enum_plans.get(&ty) {
            return plan.clone();
        }
        let (starts, shared) = share(self.sigs, variants);
        let layout = self.ctx.layouts.of(ty);
        let mut entries: Vec<Uses> = shared.iter().map(|_| SmallVec::new()).collect();
        for (v, fields) in variants.iter().enumerate() {
            let mut own = SmallVec::<[Entry; 8]>::new();
            for (i, &field) in fields.iter().enumerate() {
                self.stored_leaves(field, layout.field_offset(v as u32, i as u32), &mut own);
            }
            for (leaf, entry) in (starts[v]..).zip(own) {
                match entries[leaf].iter_mut().find(|(other, _)| *other == entry) {
                    Some((_, users)) => users.push(v as u32),
                    None => entries[leaf].push((entry, smallvec![v as u32])),
                }
            }
        }
        let parts = self.parts(&entries, layout.size);
        let plan = Rc::new(Plan { entries, parts });
        self.ctx.enum_plans.insert(ty, plan.clone());
        plan
    }

    /// What each leaf of a `ty` at `offset` is in memory.
    fn stored_leaves(&mut self, ty: Ty, offset: u64, out: &mut SmallVec<[Entry; 8]>) {
        let sigs = self.sigs;
        debug_assert!(!is_memory(sigs, ty), "an enum of memory types is one");
        if is_fat(sigs, ty) {
            let metadata = keel_type(metadata_leaf(sigs, ty)).expect("metadata is a scalar");
            out.push((offset, Stored::Scalar(Type::Ptr)));
            out.push((offset + 8, Stored::Scalar(metadata)));
        } else if flux_solve::variants(sigs, ty).is_some() {
            let count = leaf_count(sigs, ty) as u32;
            out.extend((0..count).map(|leaf| (offset, Stored::Enum(ty, leaf))));
        } else if let Some(fields) = flux_solve::fields(sigs, ty) {
            let layout = self.ctx.layouts.of(ty);
            for (i, &field) in fields.iter().enumerate() {
                self.stored_leaves(field, offset + layout.field_offset(0, i as u32), out);
            }
        } else if let Some(scalar) = keel_type(ty) {
            out.push((offset, Stored::Scalar(scalar)));
        }
    }

    fn parts(&mut self, entries: &[Uses], size: u64) -> Option<Vec<Part>> {
        let mut parts = Vec::new();
        for (leaf, entries) in entries.iter().enumerate() {
            let [((offset, stored), _)] = entries.as_slice() else {
                return None;
            };
            let bytes = match *stored {
                Stored::Scalar(scalar) => Layout::Scalar(scalar).size(),
                Stored::Enum(ty, 0) => self.ctx.layouts.of(ty).size,
                // Written with the first.
                Stored::Enum(..) => continue,
            };
            let end = offset + bytes;
            if end > size
                || parts
                    .iter()
                    .any(|part: &Part| part.offset < end && *offset < part.end)
            {
                return None;
            }
            parts.push(Part {
                leaf,
                offset: *offset,
                end,
                stored: *stored,
            });
        }
        Some(parts)
    }

    /// The leaves of the enum `ty` at `address`, after `discriminant`.
    pub(super) fn load_variants(
        &mut self,
        address: Value,
        ty: Ty,
        variants: &[&'static [Ty]],
        discriminant: Value,
        out: &mut Values,
    ) {
        let TyKind::Adt(adt, _) = ty.kind() else {
            unreachable!("enums are nominal types")
        };
        let plan = self.enum_plan(ty, variants);
        // Enums inside of this one, loaded whole.
        let mut inner = SmallVec::<[((u64, Ty), Values); 2]>::new();
        let mut load = |this: &mut Self, (offset, stored): Entry| match stored {
            Stored::Scalar(scalar) => {
                let at = this.offset(address, offset);
                this.b.ins().load_with_flags(
                    scalar,
                    at,
                    address_flags(&this.address_align, at, scalar),
                )
            }
            Stored::Enum(ty, leaf) => {
                let known = inner.iter().find(|(key, _)| *key == (offset, ty));
                if let Some((_, values)) = known {
                    return values[leaf as usize];
                }
                let at = this.offset(address, offset);
                let values = this.load_value(at, ty);
                let value = values[leaf as usize];
                inner.push(((offset, ty), values));
                value
            }
        };
        for entries in &plan.entries {
            // What most variants have there, unless it is another.
            let most = (0..entries.len())
                .max_by_key(|&i| entries[i].1.len())
                .expect("a leaf has a variant");
            let mut value = load(self, entries[most].0);
            for (i, (entry, users)) in entries.iter().enumerate() {
                if i == most {
                    continue;
                }
                let other = load(self, *entry);
                for &v in users {
                    let is = self.is_variant(discriminant, adt.strukt, v);
                    value = self.b.ins().select(is, other, value);
                }
            }
            out.push(value);
        }
    }

    fn is_variant(
        &mut self,
        discriminant: Value,
        strukt: flux_hir::StructId,
        variant: u32,
    ) -> Value {
        let int = flux_ty::discriminant_ty(&self.ctx.hir.items, strukt);
        let bits = self.ctx.discriminant(strukt, variant);
        let bits = self.int_const(bits, int);
        self.b.ins().icmp(IntCC::Eq, discriminant, bits)
    }

    /// Stores the enum `ty`, held as `values`, without testing its variant, if
    /// its leaves and its tag allow it.
    pub(super) fn store_leaves(
        &mut self,
        address: Value,
        ty: Ty,
        variants: &[&'static [Ty]],
        tag: flux_mir::layout::Tag,
        values: &[Value],
    ) -> bool {
        let TyKind::Adt(adt, _) = ty.kind() else {
            unreachable!("enums are nominal types")
        };
        let plan = self.enum_plan(ty, variants);
        let Some(parts) = &plan.parts else {
            return false;
        };
        // A niche is in a leaf of the untagged variant. The others write
        // their own values there.
        let niche = match tag.encoding {
            TagEncoding::Direct => None,
            TagEncoding::Niche { .. } => {
                let end = tag.offset + u64::from(tag.bytes);
                let part = parts.iter().position(|part| {
                    matches!(part.stored, Stored::Scalar(_))
                        && (part.offset, part.end) == (tag.offset, end)
                });
                let Some(part) = part else {
                    return false;
                };
                let Some(value) = self.niche_value(ty, adt.strukt, tag, values[0]) else {
                    return false;
                };
                Some((part, value))
            }
        };
        for (i, part) in parts.iter().enumerate() {
            let at = self.offset(address, part.offset);
            match part.stored {
                Stored::Scalar(scalar) => {
                    let mut value = values[1 + part.leaf];
                    if let Some((tagged, (is_untagged, niche))) = niche
                        && tagged == i
                    {
                        let niche = if scalar == Type::Ptr {
                            let convert = keel_ir::ConvertOp::IntToPtr;
                            self.b.ins().convert(convert, Type::Ptr, niche)
                        } else {
                            niche
                        };
                        value = self.b.ins().select(is_untagged, value, niche);
                    }
                    self.b.ins().store_with_flags(
                        value,
                        at,
                        address_flags(&self.address_align, at, scalar),
                    );
                }
                Stored::Enum(ty, _) => {
                    let first = 1 + part.leaf;
                    let count = leaf_count(self.sigs, ty);
                    self.store(at, ty, &values[first..first + count]);
                }
            }
        }
        if niche.is_none() {
            self.store_tag_of(address, ty, values[0]);
        }
        true
    }

    /// Whether `discriminant` is the untagged variant's, and what any other
    /// variant writes to the niche, if that is at most one operation.
    fn niche_value(
        &mut self,
        ty: Ty,
        strukt: flux_hir::StructId,
        tag: flux_mir::layout::Tag,
        discriminant: Value,
    ) -> Option<(Value, Value)> {
        let TagEncoding::Niche {
            untagged,
            first,
            last,
            start,
        } = tag.encoding
        else {
            return None;
        };
        let int = tag_int(tag.bytes);
        let mut tagged = (first..=last).filter(|&v| v != untagged);
        let only = tagged.next()?;
        let value = if tagged.next().is_none() {
            let (_, _, bits) = self.ctx.tag_store(ty, strukt, only)?;
            self.int_const(bits, int)
        } else {
            let indices = (first..=last).all(|v| self.ctx.discriminant(strukt, v) == u128::from(v));
            if !indices {
                return None;
            }
            let from = flux_ty::discriminant_ty(&self.ctx.hir.items, strukt);
            let index = if int.bits() < from.bits() {
                self.b.ins().trunc(int_type(int), discriminant)
            } else if int.bits() > from.bits() {
                self.b.ins().uext(int_type(int), discriminant)
            } else {
                discriminant
            };
            let bits = start.wrapping_sub(u128::from(first));
            let base = self.int_const(bits & (u128::MAX >> (128 - int.bits())), int);
            self.b.ins().iadd(index, base)
        };
        Some((self.is_variant(discriminant, strukt, untagged), value))
    }

    /// The leaves of a `ty` that is its variant `variant`, whose fields'
    /// leaves are `payload`.
    pub(super) fn variant_leaves(
        &mut self,
        ty: Ty,
        strukt: flux_hir::StructId,
        variant: u32,
        payload: Values,
    ) -> Values {
        let bits = self.ctx.discriminant(strukt, variant);
        let int = flux_ty::discriminant_ty(&self.ctx.hir.items, strukt);
        let mut values: Values = smallvec![self.int_const(bits, int)];
        let types = leaves_of(self.sigs, ty);
        let start = variant_start(self.sigs, ty, variant);
        for &leaf in &types[1..start] {
            values.extend(self.zeroes(leaf));
        }
        let end = start + payload.len();
        values.extend(payload);
        for &leaf in &types[end..] {
            values.extend(self.zeroes(leaf));
        }
        values
    }
}
