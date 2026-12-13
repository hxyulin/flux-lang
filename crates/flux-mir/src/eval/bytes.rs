//! The target byte representation used by constant reinterpretation.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use smallvec::{SmallVec, smallvec};

use super::{
    DEPTH_LIMIT, EvalError, Evaluator, MAX_ELEMENTS, TextRange, Ty, TyKind, Value, error,
    pointer_pointee, unsupported_view,
};
use crate::layout::{Shape, TagEncoding};

mod paged;
use paged::Paged;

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
#[derive(Debug, Clone)]
pub struct Bytes {
    data: SmallVec<[u8; 16]>,
    initialized: SmallVec<[bool; 16]>,
    pub(crate) relocations: BTreeMap<u64, Relocation>,
    paged: Option<Box<Paged>>,
}

impl PartialEq for Bytes {
    fn eq(&self, other: &Self) -> bool {
        if self.byte_len() != other.byte_len() {
            return false;
        }
        let same_payload = match (&self.paged, &other.paged) {
            (None, None) => self.data == other.data && self.initialized == other.initialized,
            (Some(left), Some(right)) => left.matches(right),
            (Some(paged), None) => paged.matches_dense(&other.data, &other.initialized),
            (None, Some(paged)) => paged.matches_dense(&self.data, &self.initialized),
        };
        same_payload && self.relocations == other.relocations
    }
}

impl Eq for Bytes {}

impl Bytes {
    /// The byte storage, with zeroes in unwritten bytes.
    pub fn data(&self) -> Cow<'_, [u8]> {
        self.data_range(0, self.byte_len())
    }

    /// Copy a complete allocation's bytes into an equally sized destination.
    pub fn copy_data(&self, destination: &mut [u8]) {
        assert_eq!(self.byte_len(), destination.len() as u64);
        if let Some(paged) = &self.paged {
            paged.copy_data(0, destination);
        } else {
            destination.copy_from_slice(&self.data);
        }
    }

    fn data_range(&self, offset: u64, size: u64) -> Cow<'_, [u8]> {
        if let Some(paged) = &self.paged {
            let mut data = vec![0; size as usize];
            paged.copy_data(offset, &mut data);
            Cow::Owned(data)
        } else {
            Cow::Borrowed(&self.data[offset as usize..(offset + size) as usize])
        }
    }

    pub(crate) fn initialized_bits(&self) -> Cow<'_, [bool]> {
        if let Some(paged) = &self.paged {
            let mut initialized = vec![paged.default.is_some(); paged.len as usize];
            paged.pages(0, paged.len, |at, _, init| {
                initialized[at as usize..at as usize + init.len()].copy_from_slice(init);
            });
            Cow::Owned(initialized)
        } else {
            Cow::Borrowed(&self.initialized)
        }
    }

    /// The allocation's size in bytes.
    pub fn byte_len(&self) -> u64 {
        self.paged
            .as_ref()
            .map_or(self.data.len() as u64, |bytes| bytes.len)
    }

    pub(crate) const PAGE_SIZE: usize = paged::PAGE;

    pub(crate) fn is_paged(&self) -> bool {
        self.paged.is_some()
    }

    pub(crate) fn paged_default(&self) -> Option<u8> {
        self.paged.as_ref().and_then(|paged| paged.default)
    }

    pub(crate) fn paged_page_count(&self) -> usize {
        self.paged.as_ref().map_or(0, |paged| paged.page_count())
    }

    pub(crate) fn visit_paged_pages<E>(
        &self,
        mut visit: impl FnMut(u64, &[u8], &[bool]) -> Result<(), E>,
    ) -> Result<(), E> {
        if let Some(paged) = &self.paged {
            for (index, data, initialized) in paged.raw_pages() {
                visit(index, data, initialized)?;
            }
        }
        Ok(())
    }

    pub(crate) fn from_paged_parts(
        len: u64,
        default: Option<u8>,
        pages: Vec<(u64, Vec<u8>, Vec<bool>)>,
        relocations: BTreeMap<u64, Relocation>,
    ) -> Self {
        Self {
            data: SmallVec::new(),
            initialized: SmallVec::new(),
            relocations,
            paged: Some(Box::new(Paged::from_raw_pages(len, default, pages))),
        }
    }

    pub(crate) fn from_parts(
        data: SmallVec<[u8; 16]>,
        initialized: SmallVec<[bool; 16]>,
        relocations: BTreeMap<u64, Relocation>,
    ) -> Self {
        Self {
            data,
            initialized,
            relocations,
            paged: None,
        }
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
        self.copy_payload(offset, source, 0, source.byte_len());
        for (&at, pointer) in &source.relocations {
            self.insert_relocation(offset + at, pointer.clone());
        }
    }

    fn copy_payload(&mut self, offset: u64, source: &Self, from: u64, len: u64) {
        if let Some(paged) = &source.paged {
            self.fill(offset, len, paged.default);
            paged.pages(from, len, |at, data, initialized| {
                self.write_payload(offset + at, data, Some(initialized));
            });
        } else {
            let at = from as usize..(from + len) as usize;
            self.write_payload(
                offset,
                &source.data[at.clone()],
                Some(&source.initialized[at]),
            );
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
        let mut storage = Self::new(size);
        storage.copy_payload(0, self, offset, size);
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
        self.fill(offset, size, None);
    }

    pub(super) fn from_data(data: &[u8]) -> Self {
        Self {
            data: SmallVec::from_slice(data),
            initialized: smallvec![true; data.len()],
            relocations: BTreeMap::new(),
            paged: None,
        }
    }

    fn new(size: u64) -> Self {
        if size > MAX_ELEMENTS {
            return Self {
                data: SmallVec::new(),
                initialized: SmallVec::new(),
                relocations: BTreeMap::new(),
                paged: Some(Box::new(Paged::new(size))),
            };
        }
        Self {
            data: smallvec![0; size as usize],
            initialized: smallvec![false; size as usize],
            relocations: BTreeMap::new(),
            paged: None,
        }
    }

    fn write(&mut self, offset: u64, data: &[u8]) {
        self.write_payload(offset, data, None);
    }

    fn fill(&mut self, offset: u64, size: u64, value: Option<u8>) {
        if let Some(paged) = &mut self.paged {
            paged.fill(offset, size, value);
            return;
        }
        let at = offset as usize..(offset + size) as usize;
        self.data[at.clone()].fill(value.unwrap_or(0));
        self.initialized[at].fill(value.is_some());
    }

    pub(super) fn all_initialized(&self, offset: u64, size: u64) -> bool {
        if let Some(paged) = &self.paged {
            return paged.initialized(offset, size);
        }
        !self.initialized[offset as usize..(offset + size) as usize].contains(&false)
    }

    fn uniform(&self, offset: u64, size: u64) -> Option<u8> {
        if self.relocation_overlapping(offset, size).is_some() {
            return None;
        }
        if let Some(paged) = &self.paged {
            return paged.uniform(offset, size);
        }
        let data = &self.data[offset as usize..(offset + size) as usize];
        let first = data.first().copied().unwrap_or(0);
        (data.iter().all(|&byte| byte == first) && self.all_initialized(offset, size))
            .then_some(first)
    }

    fn write_payload(&mut self, offset: u64, data: &[u8], initialized: Option<&[bool]>) {
        if let Some(paged) = &mut self.paged {
            paged.write(offset, data, initialized);
            return;
        }
        let at = offset as usize..offset as usize + data.len();
        self.data[at.clone()].copy_from_slice(data);
        if let Some(initialized) = initialized {
            self.initialized[at].copy_from_slice(initialized);
        } else {
            self.initialized[at].fill(true);
        }
    }

    fn write_bits(&mut self, offset: u64, size: u64, bits: u128) {
        self.write(offset, &bits.to_le_bytes()[..size as usize]);
    }

    pub(super) fn relocation_overlapping(&self, offset: u64, size: u64) -> Option<&Relocation> {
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
        if !self.all_initialized(0, self.byte_len()) {
            return Err(error(range, "use of an uninitialized value".into()));
        }
        Ok(self.data().into_owned())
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
        if !self.all_initialized(offset, size) {
            return Err(error(range, "use of an uninitialized value".into()));
        }
        let mut bits = [0; 16];
        let bytes = &mut bits[..size as usize];
        if let Some(paged) = &self.paged {
            paged.copy_data(offset, bytes);
        } else {
            bytes.copy_from_slice(&self.data[offset as usize..(offset + size) as usize]);
        }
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
            if let Some(ty) = to.as_int() {
                let mut represented = from;
                if matches!(from.kind(), TyKind::Adt(..)) {
                    let discriminants = self.layout_discriminants(from, range)?;
                    let layouts =
                        crate::layout::Layouts::new(self.items, self.sigs, &discriminants);
                    while let Some(field) = layouts.transparent_field(represented) {
                        represented = field;
                    }
                }
                if represented.is_pointer() || matches!(represented.kind(), TyKind::FnPtr(_)) {
                    let pointer = if represented == from {
                        value
                    } else {
                        self.reinterpret_bytes(&value, from, source.size, 0, represented, range)?
                    };
                    let bits = self.runtime_address(pointer, represented, true, range)?;
                    return Ok(Value::Int {
                        bits: u128::from(bits),
                        ty,
                    });
                }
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
        if !layout.exact || self.sigs.is_unsized(ty) {
            return Err(unsupported_view(range));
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
            || offset
                .checked_add(written.size)
                .is_none_or(|end| end > layout.size)
        {
            return Err(unsupported_view(range));
        }
        let mut incoming = Bytes::new(written.size);
        self.encode_bytes(&mut incoming, 0, target, value, range, 0)?;
        let Value::Memory { bytes, .. } = stored else {
            unreachable!("addressable allocations use bytes");
        };
        let bytes = Arc::make_mut(bytes);
        bytes.clear(offset, written.size);
        bytes.copy_from(offset, &incoming);
        Ok(())
    }

    pub(super) fn fill_bytes(stored: &mut Value, offset: u64, size: u64, byte: u8) {
        let Value::Memory { bytes, .. } = stored else {
            unreachable!("addressable allocations use bytes");
        };
        let bytes = Arc::make_mut(bytes);
        bytes.clear(offset, size);
        bytes.fill(offset, size, Some(byte));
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
                if source.byte_len() != layout.size {
                    return Err(unsupported_view(range));
                }
                bytes.copy_from(offset, source);
            }
            Value::ByteFill { byte, .. } => {
                bytes.fill(offset, layout.size, Some(*byte));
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
                bytes.fill(offset, layout.size, Some(0));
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
                .filter(|p| p.part_start == 0 && p.part_len == layout.size && p.size == layout.size)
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
            // Reading an 8-byte thin pointer from the data word of a 16-byte wide-pointer relocation.
            if layout.size == 8
                && ty.is_pointer()
                && let Some(pointer) = bytes.relocations.get(&offset).filter(|p| {
                    p.part_start == 0 && p.part_len >= 8 && p.size == 16 && p.ty.is_pointer()
                })
            {
                if let Value::DynPointer {
                    pointer: data_ptr,
                    concrete,
                    mutable,
                    ..
                } = pointer.value.as_ref()
                {
                    return self.memory_value(
                        data_ptr,
                        Ty::raw_ptr(*mutable, *concrete),
                        0,
                        ty,
                        range,
                        depth + 1,
                    );
                }
                return self.memory_value(&pointer.value, pointer.ty, 0, ty, range, depth + 1);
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
                && (*count >= super::MIN_FILL
                    || bytes.relocation_overlapping(offset, layout.size).is_some())
            {
                return Ok(Value::Memory {
                    ty,
                    bytes: Arc::new(bytes.slice(offset, layout.size)),
                });
            }
            if super::keeps_array_fill(ty, 0)
                && let Some(byte) = bytes.uniform(offset, layout.size)
                && super::keeps_array_fill(ty, byte)
            {
                return Ok(Value::ByteFill { ty, byte });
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
            if bytes.relocation_overlapping(offset, layout.size).is_some()
                || !bytes.all_initialized(offset, layout.size)
            {
                return Ok(Value::Memory {
                    ty,
                    bytes: Arc::new(bytes.slice(offset, layout.size)),
                });
            }
            return Ok(Value::UnionBytes(
                bytes.data_range(offset, layout.size).as_ref().into(),
            ));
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
