//! The target byte representation used by constant reinterpretation.

use std::collections::BTreeMap;
use std::sync::Arc;

use smallvec::{SmallVec, smallvec};

use super::{
    DEPTH_LIMIT, EvalError, Evaluator, MAX_ELEMENTS, TextRange, Ty, TyKind, Value, error,
    pointer_pointee, unsupported_view,
};
use crate::layout::{Shape, TagEncoding};

/// CTFE can copy a pointer's representation without knowing its machine address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relocation {
    pub(crate) value: Arc<Value>,
    pub(crate) ty: Ty,
    pub(crate) size: u64,
    pub(crate) part_start: u64,
    pub(crate) part_len: u64,
}

impl Relocation {
    fn same_pointer(&self, other: &Self) -> bool {
        fn same_value(left: &Value, right: &Value) -> bool {
            match (left, right) {
                (Value::Ref(left), Value::Ref(right))
                | (Value::InteriorRef(left), Value::InteriorRef(right)) => Arc::ptr_eq(left, right),
                (
                    Value::PointerView {
                        pointer: left,
                        source: ls,
                        target: lt,
                    },
                    Value::PointerView {
                        pointer: right,
                        source: rs,
                        target: rt,
                    },
                ) => ls == rs && lt == rt && same_value(left, right),
                (
                    Value::PointerOffset {
                        pointer: left,
                        source: ls,
                        offset: lo,
                        target: lt,
                        len: ll,
                    },
                    Value::PointerOffset {
                        pointer: right,
                        source: rs,
                        offset: ro,
                        target: rt,
                        len: rl,
                    },
                ) => ls == rs && lo == ro && lt == rt && ll == rl && same_value(left, right),
                (
                    Value::Static(_)
                    | Value::StaticPart { .. }
                    | Value::FramePointer { .. }
                    | Value::Function(_)
                    | Value::RawAddr(_),
                    _,
                ) => left == right,
                _ => false,
            }
        }
        self.ty == other.ty
            && self.size == other.size
            && (Arc::ptr_eq(&self.value, &other.value) || same_value(&self.value, &other.value))
    }
}

/// Bytes and provenance for an allocation of constant storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bytes {
    pub(crate) data: SmallVec<[u8; 16]>,
    pub(crate) initialized: SmallVec<[bool; 16]>,
    pub(crate) relocations: BTreeMap<u64, Relocation>,
}

impl Bytes {
    /// The byte storage, with zeroes in unwritten bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Pointer relocations in allocation order.
    pub fn pointers(&self) -> impl Iterator<Item = (u64, Ty, &Value)> {
        self.relocations
            .iter()
            .map(|(&offset, pointer)| (offset, pointer.ty, pointer.value.as_ref()))
    }

    pub(crate) fn has_partial_pointers(&self) -> bool {
        self.relocations
            .values()
            .any(|pointer| pointer.part_len != pointer.size)
    }

    fn copy_from(&mut self, offset: u64, source: &Self) {
        let start = offset as usize;
        let end = start + source.data.len();
        self.data[start..end].copy_from_slice(&source.data);
        self.initialized[start..end].copy_from_slice(&source.initialized);
        for (&at, pointer) in &source.relocations {
            self.insert_relocation(offset + at, pointer.clone());
        }
    }

    fn insert_relocation(&mut self, mut at: u64, mut pointer: Relocation) {
        let contiguous = |left: &Relocation, right: &Relocation| {
            left.part_start + left.part_len == right.part_start && left.same_pointer(right)
        };
        if pointer.part_start != 0
            && let Some((&before, previous)) = self.relocations.range(..at).next_back()
            && before + previous.part_len == at
            && contiguous(previous, &pointer)
        {
            at = before;
            pointer.part_start = previous.part_start;
            pointer.part_len += previous.part_len;
            self.relocations.remove(&before);
        }
        let end = at + pointer.part_len;
        if pointer.part_start + pointer.part_len < pointer.size
            && let Some(next) = self.relocations.get(&end)
            && contiguous(&pointer, next)
        {
            pointer.part_len += next.part_len;
            self.relocations.remove(&end);
        }
        self.relocations.insert(at, pointer);
    }

    fn first_overlap(&self, offset: u64) -> u64 {
        self.relocations
            .range(..offset)
            .next_back()
            .filter(|&(start, p)| *start + p.part_len > offset)
            .map_or(offset, |(&start, _)| start)
    }

    fn slice(&self, offset: u64, size: u64) -> Self {
        let end = offset + size;
        let at = offset as usize..end as usize;
        let mut storage = Self::new(size);
        storage.data.copy_from_slice(&self.data[at.clone()]);
        storage.initialized.copy_from_slice(&self.initialized[at]);
        if size != 0 {
            for (&start, pointer) in self.relocations.range(self.first_overlap(offset)..end) {
                let left = start.max(offset);
                let right = (start + pointer.part_len).min(end);
                let mut fragment = pointer.clone();
                fragment.part_start += left - start;
                fragment.part_len = right - left;
                storage.relocations.insert(left - offset, fragment);
            }
        }
        storage
    }

    fn clear(&mut self, offset: u64, size: u64) {
        if size == 0 {
            return;
        }
        let end = offset + size;
        let overlapping: SmallVec<[_; 2]> = self
            .relocations
            .range(self.first_overlap(offset)..end)
            .map(|(&at, _)| at)
            .collect();
        for at in overlapping {
            let mut pointer = self
                .relocations
                .remove(&at)
                .expect("overlapping relocation exists");
            let pointer_end = at + pointer.part_len;
            if at < offset {
                self.relocations.insert(
                    at,
                    Relocation {
                        part_len: offset - at,
                        ..pointer.clone()
                    },
                );
            }
            if pointer_end > end {
                pointer.part_start += end - at;
                pointer.part_len = pointer_end - end;
                self.relocations.insert(end, pointer);
            }
        }
        self.data[offset as usize..end as usize].fill(0);
        self.initialized[offset as usize..end as usize].fill(false);
    }

    pub(super) fn from_data(data: &[u8]) -> Self {
        Self {
            data: SmallVec::from_slice(data),
            initialized: smallvec![true; data.len()],
            relocations: BTreeMap::new(),
        }
    }

    fn new(size: u64) -> Self {
        Self {
            data: smallvec![0; size as usize],
            initialized: smallvec![false; size as usize],
            relocations: BTreeMap::new(),
        }
    }

    fn write(&mut self, offset: u64, data: &[u8]) {
        let at = offset as usize..offset as usize + data.len();
        self.data[at.clone()].copy_from_slice(data);
        self.initialized[at].fill(true);
    }

    fn write_bits(&mut self, offset: u64, size: u64, bits: u128) {
        self.write(offset, &bits.to_le_bytes()[..size as usize]);
    }

    fn relocation_overlapping(&self, offset: u64, size: u64) -> Option<&Relocation> {
        if size == 0 {
            return None;
        }
        self.relocations
            .range(..offset + size)
            .next_back()
            .filter(|&(start, pointer)| *start + pointer.part_len > offset)
            .map(|(_, pointer)| pointer)
    }

    pub(super) fn read_concrete(&self, range: TextRange) -> Result<Vec<u8>, EvalError> {
        if !self.relocations.is_empty() {
            return Err(error(range, "unable to read pointer as bytes".into()));
        }
        if self.initialized.contains(&false) {
            return Err(error(range, "use of an uninitialized value".into()));
        }
        Ok(self.data.to_vec())
    }

    pub(super) fn read_bits(
        &self,
        offset: u64,
        size: u64,
        range: TextRange,
    ) -> Result<u128, EvalError> {
        if self.relocation_overlapping(offset, size).is_some() {
            return Err(error(range, "unable to turn pointer into integer".into()));
        }
        let at = offset as usize..(offset + size) as usize;
        if self.initialized[at.clone()].contains(&false) {
            return Err(error(range, "use of an uninitialized value".into()));
        }
        let mut bits = [0; 16];
        bits[..size as usize].copy_from_slice(&self.data[at]);
        Ok(u128::from_le_bytes(bits))
    }
}

impl Evaluator<'_> {
    pub(super) fn transmute(
        &mut self,
        value: Value,
        from: Ty,
        to: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let from = flux_solve::traits::normalize(self.items, self.sigs, &[], from);
        let to = flux_solve::traits::normalize(self.items, self.sigs, &[], to);
        let source = self.view_layout(from, range)?;
        let target = self.view_layout(to, range)?;
        if source.size != target.size {
            return Err(error(
                range,
                "cannot transmute between types of different sizes".into(),
            ));
        }
        if self.is_runtime() && source.size == 8 {
            if (from.is_pointer() || matches!(from.kind(), TyKind::FnPtr(_)))
                && let Some(ty) = to.as_int()
            {
                let bits = self.runtime_address(value, from, true, range)?;
                return Ok(Value::Int {
                    bits: u128::from(bits),
                    ty,
                });
            }
            if let Value::Int { bits, .. } = value
                && matches!(to.kind(), TyKind::FnPtr(_))
            {
                return self.runtime_function_at(bits as u64, range);
            }
            if let Value::Int { bits, .. } = value
                && matches!(to.kind(), TyKind::RawPtr(..))
            {
                return Ok(self.runtime_from_address(bits as u64, to));
            }
        }
        if !source.exact || !target.exact || source.size > MAX_ELEMENTS {
            return self.memory_value(&value, from, 0, to, range, 0);
        }
        // These cases already retain the value's identity and avoid a round trip.
        if from == to || (from.is_pointer() && to.is_pointer()) {
            return self.memory_value(&value, from, 0, to, range, 0);
        }
        self.reinterpret_bytes(&value, from, source.size, 0, to, range)
    }

    pub(super) fn reinterpret_bytes(
        &mut self,
        value: &Value,
        from: Ty,
        size: u64,
        offset: u64,
        to: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let mut bytes = Bytes::new(size);
        self.encode_bytes(&mut bytes, 0, from, value, range, 0)?;
        self.decode_bytes(&bytes, offset, to, range, 0)
    }

    /// Lower addressable storage when its layout is known.
    pub(super) fn byte_storage(
        &mut self,
        value: Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if matches!(value, Value::Memory { .. }) {
            return Ok(value);
        }
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        let layout = self.view_layout(ty, range)?;
        if !layout.exact || layout.size > MAX_ELEMENTS || self.sigs.is_unsized(ty) {
            return Ok(value);
        }
        let mut bytes = Bytes::new(layout.size);
        self.encode_bytes(&mut bytes, 0, ty, &value, range, 0)?;
        Ok(Value::Memory {
            ty,
            bytes: Arc::new(bytes),
        })
    }

    pub(super) fn overwrite_bytes(
        &mut self,
        stored: &mut Value,
        ty: Ty,
        offset: u64,
        value: &Value,
        target: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let layout = self.view_layout(ty, range)?;
        let written = self.view_layout(target, range)?;
        if !layout.exact
            || !written.exact
            || layout.size > MAX_ELEMENTS
            || offset
                .checked_add(written.size)
                .is_none_or(|end| end > layout.size)
        {
            return Err(unsupported_view(range));
        }
        let mut incoming = Bytes::new(written.size);
        self.encode_bytes(&mut incoming, 0, target, value, range, 0)?;
        if let Value::Memory { bytes, .. } = stored {
            let bytes = Arc::make_mut(bytes);
            bytes.clear(offset, written.size);
            bytes.copy_from(offset, &incoming);
        } else {
            let mut bytes = Bytes::new(layout.size);
            self.encode_bytes(&mut bytes, 0, ty, stored, range, 0)?;
            bytes.clear(offset, written.size);
            bytes.copy_from(offset, &incoming);
            *stored = Value::Memory {
                ty,
                bytes: Arc::new(bytes),
            };
        }
        Ok(())
    }

    pub(super) fn copy_bytes(
        &mut self,
        source: &Value,
        source_ty: Ty,
        source_offset: u64,
        size: u64,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let storage = self.byte_storage(source.clone(), source_ty, range)?;
        let Value::Memory { bytes, .. } = &storage else {
            return Err(unsupported_view(range));
        };
        let ty = Ty::array(Ty::int(flux_ty::IntTy::U8), size);
        Ok(Value::Memory {
            ty,
            bytes: Arc::new(bytes.slice(source_offset, size)),
        })
    }

    fn encode_bytes(
        &mut self,
        bytes: &mut Bytes,
        offset: u64,
        ty: Ty,
        value: &Value,
        range: TextRange,
        depth: u32,
    ) -> Result<(), EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        self.charge_view(1, range)?;
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        let layout = self.view_layout(ty, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        if layout.size == 0 {
            return Ok(());
        }
        match value {
            Value::Uninit(_) => {}
            Value::Memory { bytes: source, .. } => {
                if source.data.len() as u64 != layout.size {
                    return Err(unsupported_view(range));
                }
                bytes.copy_from(offset, source);
            }
            Value::ByteFill { byte, .. } => {
                let at = offset as usize..(offset + layout.size) as usize;
                bytes.data[at.clone()].fill(*byte);
                bytes.initialized[at].fill(true);
            }
            Value::Int { bits, .. } => bytes.write_bits(offset, layout.size, *bits),
            Value::Float { bits, .. } => bytes.write_bits(offset, layout.size, u128::from(*bits)),
            Value::Bool(value) => bytes.write_bits(offset, 1, u128::from(*value)),
            Value::RawAddr(address) if layout.size == 8 => {
                bytes.write_bits(offset, 8, u128::from(*address));
            }
            Value::UnionBytes(data) => bytes.write(offset, data),
            Value::Union { field, value } => {
                let ty = flux_solve::fields(self.sigs, ty)
                    .and_then(|fields| fields.get(*field as usize).copied())
                    .ok_or_else(|| unsupported_view(range))?;
                self.encode_bytes(bytes, offset, ty, value, range, depth + 1)?;
            }
            Value::Aggregate(fields) => {
                self.encode_fields(bytes, offset, ty, 0, fields, range, depth)?;
            }
            Value::Variant {
                strukt,
                index,
                fields,
            } => {
                if let Shape::Enum { tag: Some(tag), .. } = layout.shape {
                    let bits = match tag.encoding {
                        TagEncoding::Direct => Some(self.discriminant(*strukt, *index)?),
                        TagEncoding::Niche {
                            untagged,
                            first,
                            start,
                            ..
                        } => (*index != untagged)
                            .then(|| start.wrapping_add(u128::from(*index - first))),
                    };
                    if let Some(bits) = bits {
                        bytes.write_bits(offset + tag.offset, u64::from(tag.bytes), bits);
                    }
                }
                self.encode_fields(bytes, offset, ty, *index, fields, range, depth)?;
            }
            value if ty.is_pointer() || matches!(ty.kind(), TyKind::FnPtr(_)) => {
                bytes.relocations.insert(
                    offset,
                    Relocation {
                        value: Arc::new(value.clone()),
                        ty,
                        size: layout.size,
                        part_start: 0,
                        part_len: layout.size,
                    },
                );
            }
            _ => return Err(unsupported_view(range)),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_fields(
        &mut self,
        bytes: &mut Bytes,
        offset: u64,
        ty: Ty,
        variant: u32,
        fields: &[Value],
        range: TextRange,
        depth: u32,
    ) -> Result<(), EvalError> {
        let layout = self.view_layout(ty, range)?;
        if let (TyKind::Array(element, _), Shape::Array { stride, .. }) = (ty.kind(), &layout.shape)
        {
            for (index, field) in fields.iter().enumerate() {
                self.encode_bytes(
                    bytes,
                    offset + *stride * index as u64,
                    element,
                    field,
                    range,
                    depth + 1,
                )?;
            }
        } else {
            let types = flux_solve::variant_fields(self.sigs, ty, variant)
                .ok_or_else(|| unsupported_view(range))?;
            for (index, (&ty, field)) in types.iter().zip(fields).enumerate() {
                self.encode_bytes(
                    bytes,
                    offset + layout.field_offset(variant, index as u32),
                    ty,
                    field,
                    range,
                    depth + 1,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn decode_bytes(
        &mut self,
        bytes: &Bytes,
        offset: u64,
        ty: Ty,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        self.charge_view(1, range)?;
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        let layout = self.view_layout(ty, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        if layout.uninhabited {
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        let read_bits = || bytes.read_bits(offset, layout.size, range);
        if let Some(int) = ty.scalar_int() {
            let bits = read_bits()?;
            if ty == Ty::CHAR && char::from_u32(bits as u32).is_none() {
                return Err(error(range, "invalid char in constant value".into()));
            }
            return Ok(Value::Int { bits, ty: int });
        }
        if let Some(ty) = ty.as_float() {
            return Ok(Value::Float {
                bits: read_bits()? as u64,
                ty,
            });
        }
        if ty == Ty::BOOL {
            return match read_bits()? {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err(error(range, "invalid bool in constant value".into())),
            };
        }
        if ty.is_pointer() || matches!(ty.kind(), TyKind::FnPtr(_)) {
            if let Some(pointer) = bytes
                .relocations
                .get(&offset)
                .filter(|p| p.part_len == layout.size && p.size == layout.size)
            {
                if pointer.ty == ty
                    || matches!(
                        (pointer.ty.kind(), ty.kind()),
                        (TyKind::FnPtr(_), TyKind::FnPtr(_))
                    )
                {
                    return Ok(pointer.value.as_ref().clone());
                }
                if pointer.ty.is_pointer() && ty.is_pointer() {
                    return self.memory_value(&pointer.value, pointer.ty, 0, ty, range, depth + 1);
                }
            }
            if matches!(ty.kind(), TyKind::RawPtr(..)) && layout.size == 8 {
                return Ok(Value::RawAddr(read_bits()? as u64));
            }
            return Err(unsupported_view(range));
        }
        if let (TyKind::Array(element, _), Shape::Array { stride, count }) =
            (ty.kind(), &layout.shape)
        {
            if self.maybe_uninit(element)
                && bytes.relocation_overlapping(offset, layout.size).is_some()
            {
                return Ok(Value::Memory {
                    ty,
                    bytes: Arc::new(bytes.slice(offset, layout.size)),
                });
            }
            if *count > MAX_ELEMENTS {
                return Err(unsupported_view(range));
            }
            let fields = (0..*count)
                .map(|index| {
                    self.decode_bytes(bytes, offset + *stride * index, element, range, depth + 1)
                })
                .collect::<Result<_, _>>()?;
            return Ok(Value::Aggregate(fields));
        }
        if let (TyKind::Adt(adt, _), Shape::Enum { tag, present, .. }) = (ty.kind(), &layout.shape)
        {
            let index = if let Some(tag) = tag {
                let size = u64::from(tag.bytes);
                let offset = offset + tag.offset;
                let shift = 128 - u32::from(tag.bytes) * 8;
                let truncate = |bits: u128| (bits << shift) >> shift;
                match tag.encoding {
                    TagEncoding::Direct => {
                        let bits = bytes.read_bits(offset, size, range)?;
                        self.discriminants(adt.strukt)?
                            .iter()
                            .position(|&tag| truncate(tag) == bits)
                            .ok_or_else(|| {
                                error(range, "invalid enum discriminant in constant value".into())
                            })? as u32
                    }
                    TagEncoding::Niche {
                        untagged,
                        first,
                        last,
                        start,
                    } => {
                        // A nullable pointer uses zero for its only niche.
                        // A wide reference's data pointer is the first word
                        // even when the relocation retains both words.
                        let nonnull_pointer = first == last
                            && start == 0
                            && size == 8
                            && bytes
                                .relocations
                                .get(&offset)
                                .filter(|p| p.size == p.part_len)
                                .is_some_and(|pointer| {
                                    matches!(pointer.ty.kind(), TyKind::FnPtr(_))
                                        || (pointer_pointee(pointer.ty).is_some()
                                            && self.pointer_is_null(&pointer.value, range)
                                                == Some(false))
                                });
                        if nonnull_pointer {
                            untagged
                        } else {
                            let bits = bytes.read_bits(offset, size, range)?;
                            let relative = truncate(bits.wrapping_sub(start));
                            if relative <= u128::from(last - first) {
                                first + relative as u32
                            } else {
                                untagged
                            }
                        }
                    }
                }
            } else {
                *present
            };
            let types = flux_solve::variant_fields(self.sigs, ty, index)
                .ok_or_else(|| unsupported_view(range))?;
            let fields = types
                .iter()
                .enumerate()
                .map(|(field, &ty)| {
                    self.decode_bytes(
                        bytes,
                        offset + layout.field_offset(index, field as u32),
                        ty,
                        range,
                        depth + 1,
                    )
                })
                .collect::<Result<_, _>>()?;
            return Ok(Value::Variant {
                strukt: adt.strukt,
                index,
                fields,
            });
        }
        if matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt)) {
            let at = offset as usize..(offset + layout.size) as usize;
            if bytes.relocation_overlapping(offset, layout.size).is_some()
                || bytes.initialized[at.clone()].contains(&false)
            {
                return Ok(Value::Memory {
                    ty,
                    bytes: Arc::new(bytes.slice(offset, layout.size)),
                });
            }
            return Ok(Value::UnionBytes(bytes.data[at].into()));
        }
        if matches!(ty.kind(), TyKind::FnDef(_)) {
            return Ok(Value::unit());
        }
        let types = flux_solve::fields(self.sigs, ty).ok_or_else(|| unsupported_view(range))?;
        let fields = types
            .iter()
            .enumerate()
            .map(|(field, &ty)| {
                self.decode_bytes(
                    bytes,
                    offset + layout.field_offset(0, field as u32),
                    ty,
                    range,
                    depth + 1,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.validate_lang_value(ty, &fields, range)?;
        Ok(Value::Aggregate(fields.into()))
    }
}
