//! Pointer provenance, byte-offset projections, memory views, and reference validation.

use super::*;

impl Evaluator<'_> {
    /// Recover the allocation behind casts and offsets. Static projections
    /// become byte displacements in the original static, not new allocations.
    pub(super) fn pointer_origin(
        &mut self,
        mut value: Value,
        mut source: Ty,
        range: TextRange,
    ) -> Result<(Value, Ty, u64), EvalError> {
        loop {
            match value {
                Value::PointerView {
                    pointer,
                    source: original,
                    ..
                } => {
                    value = (*pointer).clone();
                    source = original;
                }
                Value::DynPointer {
                    pointer, concrete, ..
                } => {
                    value = (*pointer).clone();
                    source = Ty::raw_ptr(flux_ty::Mutability::Not, concrete);
                }
                Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } => {
                    return Ok(((*pointer).clone(), source, offset));
                }
                Value::StaticPart { id, path } => {
                    let (offset, _) = self.static_path_layout(id, &path, range)?;
                    return Ok((
                        Value::Static(id),
                        Ty::raw_ptr(flux_ty::Mutability::Not, self.sigs.consts[id]),
                        offset,
                    ));
                }
                Value::Static(id) => {
                    return Ok((
                        value,
                        Ty::raw_ptr(flux_ty::Mutability::Not, self.sigs.consts[id]),
                        0,
                    ));
                }
                _ => return Ok((value, source, 0)),
            }
        }
    }

    pub(super) fn allocation_type(
        &self,
        value: &Value,
        source: Ty,
        range: TextRange,
    ) -> Result<Ty, EvalError> {
        let ty = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
        if let Value::FramePointer { origin, ty, .. } = value {
            self.frame_allocation(*origin, range)?;
            return Ok(*ty);
        }
        let inner = match value {
            Value::Ref(value) | Value::InteriorRef(value) => Some(value),
            Value::Static(_) => None,
            _ => {
                return Err(error(
                    range,
                    "constant pointer offset requires an allocation".into(),
                ));
            }
        };
        Ok(match (ty.kind(), inner.map(|v| &**v)) {
            (TyKind::Slice(element), Some(value)) if let Some(len) = value.array_len() => {
                Ty::array(element, len)
            }
            (TyKind::Str | TyKind::CStr, Some(Value::Aggregate(elements))) => {
                Ty::array(Ty::int(IntTy::U8), elements.len() as u64)
            }
            _ => ty,
        })
    }

    pub(super) fn pointer_distance(
        &mut self,
        pointer: Value,
        origin: Value,
        pointee: Ty,
        range: TextRange,
    ) -> Result<i64, EvalError> {
        let stride = self.view_layout(pointee, range)?;
        if !stride.exact || stride.size == 0 || stride.size > i64::MAX as u64 {
            return Err(error(
                range,
                "invalid layout for constant pointer distance".into(),
            ));
        }
        let ty = Ty::raw_ptr(flux_ty::Mutability::Not, pointee);
        let (pointer, source, offset) = self.pointer_origin(pointer, ty, range)?;
        let (origin, _, base) = self.pointer_origin(origin, ty, range)?;
        let same_allocation = match (&pointer, &origin) {
            (Value::RawAddr(lhs), Value::RawAddr(rhs)) if lhs == rhs => return Ok(0),
            (Value::Static(lhs), Value::Static(rhs)) => lhs == rhs,
            (Value::Ref(lhs), Value::Ref(rhs))
            | (Value::InteriorRef(lhs), Value::InteriorRef(rhs)) => Arc::ptr_eq(lhs, rhs),
            (Value::FramePointer { origin: lhs, .. }, Value::FramePointer { origin: rhs, .. }) => {
                lhs.token == rhs.token
            }
            _ => false,
        };
        if !same_allocation {
            return Err(error(
                range,
                "constant pointer distance requires the same allocation".into(),
            ));
        }
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        if !layout.exact || layout.size > i64::MAX as u64 || offset.max(base) > layout.size {
            return Err(error(
                range,
                "constant pointer distance is out of bounds".into(),
            ));
        }
        let bytes = offset as i64 - base as i64;
        let stride = stride.size as i64;
        if bytes % stride != 0 {
            return Err(error(
                range,
                "constant pointer distance is not a whole number of elements".into(),
            ));
        }
        Ok(bytes / stride)
    }

    pub(super) fn pointer_offset(
        &mut self,
        value: Value,
        pointer_ty: Ty,
        count: i128,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let element = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        let layout = self.view_layout(element, range)?;
        if !layout.exact || layout.size > i64::MAX as u64 {
            return Err(error(
                range,
                "constant pointer element layout is not supported yet".into(),
            ));
        }
        let bytes = count
            .checked_mul(i128::from(layout.size))
            .filter(|n| i64::try_from(*n).is_ok())
            .ok_or_else(|| error(range, "constant pointer offset overflows isize".into()))?;
        // A zero displacement requires no allocation, including for null and
        // dangling raw addresses and arbitrary element counts on ZSTs.
        if bytes == 0 {
            return Ok(value);
        }
        let (pointer, source, current) = self.pointer_origin(value, pointer_ty, range)?;
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        let offset = i128::from(current) + bytes;
        if !layout.exact
            || layout.size > i64::MAX as u64
            || current > layout.size
            || offset < 0
            || offset > i128::from(layout.size)
        {
            return Err(error(
                range,
                "constant pointer offset is out of bounds".into(),
            ));
        }
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset: offset as u64,
            target: pointer_ty,
            len: None,
        })
    }

    pub(super) fn pointer_is_null(&mut self, mut value: &Value, range: TextRange) -> Option<bool> {
        loop {
            match value {
                Value::RawAddr(address) => return Some(*address == 0),
                Value::Ref(_)
                | Value::InteriorRef(_)
                | Value::Static(_)
                | Value::StaticPart { .. }
                | Value::FramePointer { .. } => return Some(false),
                Value::PointerView { pointer, .. } | Value::DynPointer { pointer, .. } => {
                    value = pointer;
                }
                Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } => {
                    if *offset == 0 {
                        value = pointer;
                        continue;
                    }
                    // A wrapping offset outside its allocation has an address
                    // that cannot be determined until the allocation is placed.
                    let storage = self.allocation_type(pointer, *source, range).ok()?;
                    let layout = self.view_layout(storage, range).ok()?;
                    return (layout.exact && *offset <= layout.size).then_some(false);
                }
                _ => return None,
            }
        }
    }

    /// Preserves metadata independently of the allocation displacement.
    pub(super) fn pointer_byte_offset(
        &mut self,
        value: Value,
        pointer_ty: Ty,
        count: i128,
        wrapping: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if count == 0 {
            return Ok(value);
        }
        if let Value::DynPointer {
            pointer,
            concrete,
            object,
            mutable,
        } = value
        {
            let pointer = self.pointer_byte_offset(
                (*pointer).clone(),
                Ty::raw_ptr(mutable, concrete),
                count,
                wrapping,
                range,
            )?;
            return Ok(Value::DynPointer {
                pointer: Arc::new(pointer),
                concrete,
                object,
                mutable,
            });
        }
        let pointee = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        if self.sigs.metadata(pointee) == flux_ty::Metadata::VTable {
            if let Value::PointerView {
                pointer, source, ..
            } = value
            {
                let shifted =
                    self.pointer_byte_offset((*pointer).clone(), source, count, wrapping, range)?;
                return Ok(pointer_view(shifted, source, pointer_ty));
            }
            return Err(unsupported_view(range));
        }
        let len = if self.sigs.metadata(pointee) == flux_ty::Metadata::Length {
            if !matches!(pointee.kind(), TyKind::Slice(_) | TyKind::Str) {
                return Err(unsupported_view(range));
            }
            Some(self.slice_pointer_len(&value, pointer_ty, range)?)
        } else {
            None
        };
        if wrapping {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            let offset = offset.wrapping_add(count as u64);
            if let Value::RawAddr(address) = pointer {
                let pointer = Value::RawAddr(address.wrapping_add(offset));
                return Ok(if len.is_some() {
                    Value::PointerOffset {
                        pointer: Arc::new(pointer),
                        source,
                        offset: 0,
                        target: pointer_ty,
                        len,
                    }
                } else {
                    pointer
                });
            }
            return Ok(Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: pointer_ty,
                len,
            });
        }
        let bytes = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(IntTy::U8));
        let shifted =
            self.pointer_offset(pointer_view(value, pointer_ty, bytes), bytes, count, range)?;
        let Value::PointerOffset {
            pointer,
            source,
            offset,
            ..
        } = shifted
        else {
            unreachable!("nonzero offset creates an allocation view")
        };
        Ok(Value::PointerOffset {
            pointer,
            source,
            offset,
            target: pointer_ty,
            len,
        })
    }

    pub(super) fn slice_pointer_len(
        &self,
        value: &Value,
        pointer_ty: Ty,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        let pointee = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        let mut view = value;
        while let Value::PointerView { pointer, .. } = view {
            view = pointer;
        }
        match view {
            Value::PointerOffset { len: Some(len), .. } => Some(*len),
            Value::Ref(inner) | Value::InteriorRef(inner) => inner.array_len(),
            Value::Static(id) => self.sigs.consts[*id].array_len(),
            Value::StaticPart { id, path } => {
                static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
                    .and_then(Ty::array_len)
            }
            Value::FramePointer { ty, .. } => ty.array_len(),
            _ => pointee.array_len(),
        }
        .ok_or_else(|| unsupported_view(range))
    }

    /// A borrow of projected promoted storage keeps the allocation of its
    /// base. Copying the projected value would change pointer identity/bounds.
    pub(super) fn projected_address(
        &mut self,
        value: Value,
        source_ty: Ty,
        projection: &[ProjectionElem],
        locals: &[Option<Value>],
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let mut ty = pointer_pointee(source_ty).ok_or_else(|| unsupported_view(range))?;
        let mut sequence_len = ty
            .array_len()
            .or_else(|| self.slice_pointer_len(&value, source_ty, range).ok());
        let (pointer, source, mut offset) = self.pointer_origin(value, source_ty, range)?;
        let mut variant = 0;
        let mut metadata = None;
        for p in projection {
            let delta = match *p {
                ProjectionElem::Downcast(v) => {
                    variant = v;
                    0
                }
                ProjectionElem::Field(i) => {
                    let layout = self.view_layout(ty, range)?;
                    if !layout.exact {
                        return Err(unsupported_view(range));
                    }
                    let at = layout.field_offset(variant, i);
                    let aggregate = ty;
                    ty = *flux_solve::variant_fields(self.sigs, ty, variant)
                        .and_then(|f| f.get(i as usize))
                        .ok_or_else(|| unsupported_view(range))?;
                    // A slice-tailed DST and its unsized field have the
                    // same element-count metadata, even through a cast.
                    if self.sigs.metadata(aggregate) != flux_ty::Metadata::Length
                        || self.sigs.metadata(ty) != flux_ty::Metadata::Length
                    {
                        sequence_len = ty.array_len();
                    }
                    variant = 0;
                    at
                }
                ProjectionElem::Index(i) => {
                    let i = index(locals, i, range)? as u64;
                    if sequence_len.is_none_or(|len| i >= len) {
                        return Err(error(range, "constant index is out of bounds".into()));
                    }
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    sequence_len = ty.array_len();
                    i.checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                ProjectionElem::ConstantIndex {
                    offset: i,
                    from_end,
                    ..
                } => {
                    let len = sequence_len.ok_or_else(|| unsupported_view(range))?;
                    let i = if from_end {
                        len.checked_sub(u64::from(i))
                    } else {
                        Some(u64::from(i))
                    }
                    .filter(|&i| i < len)
                    .ok_or_else(|| error(range, "constant index is out of bounds".into()))?;
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    sequence_len = ty.array_len();
                    i.checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                ProjectionElem::Subslice { from, to, from_end } => {
                    let len = sequence_len.ok_or_else(|| unsupported_view(range))?;
                    let end = if from_end {
                        len.checked_sub(u64::from(to))
                    } else {
                        Some(u64::from(to))
                    }
                    .filter(|&end| end <= len && u64::from(from) <= end)
                    .ok_or_else(|| error(range, "constant subslice is out of bounds".into()))?;
                    let element = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    metadata = Some(end - u64::from(from));
                    sequence_len = metadata;
                    ty = Ty::array(element, metadata.unwrap());
                    u64::from(from)
                        .checked_mul(self.view_layout(element, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                _ => return Err(unsupported_view(range)),
            };
            offset = offset
                .checked_add(delta)
                .ok_or_else(|| unsupported_view(range))?;
        }
        if self.is_runtime()
            && let Value::RawAddr(address) = pointer
            && let Some(pointee) = pointer_pointee(target)
        {
            if !self.sigs.is_unsized(pointee) && self.view_layout(pointee, range)?.size == 0 {
                return Ok(Value::RawAddr(address.wrapping_add(offset)));
            }
            if let Some(len) = sequence_len
                && match pointee.kind() {
                    TyKind::Slice(element) => {
                        len == 0 || self.view_layout(element, range)?.size == 0
                    }
                    TyKind::Str => len == 0,
                    _ => false,
                }
            {
                return Ok(Value::PointerOffset {
                    pointer: Arc::new(pointer),
                    source,
                    offset,
                    target,
                    len: Some(len),
                });
            }
        }
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        if !layout.exact || offset > layout.size {
            return Err(error(
                range,
                "constant pointer offset is out of bounds".into(),
            ));
        }
        if metadata.is_none()
            && pointer_pointee(target)
                .is_some_and(|pointee| self.sigs.metadata(pointee) == flux_ty::Metadata::Length)
        {
            metadata = sequence_len;
        }
        if pointer_pointee(target).is_some_and(|ty| self.sigs.is_unsized(ty)) && metadata.is_none()
        {
            return Err(unsupported_view(range));
        }
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset,
            target,
            len: metadata,
        })
    }

    /// The byte displacement within the static and whether it selects a union field.
    pub(super) fn static_path_layout(
        &mut self,
        id: ConstId,
        path: &[StaticProjection],
        range: TextRange,
    ) -> Result<(u64, bool), EvalError> {
        let mut ty = self.sigs.consts[id];
        let mut offset = 0;
        let mut variant = 0;
        let mut union_field = false;
        for projection in path.iter() {
            ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
            let delta = match *projection {
                StaticProjection::Downcast(v) => {
                    variant = v;
                    0
                }
                StaticProjection::Field(field) => {
                    union_field |= matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt));
                    let delta = self.view_layout(ty, range)?.field_offset(variant, field);
                    ty = *flux_solve::variant_fields(self.sigs, ty, variant)
                        .and_then(|f| f.get(field as usize))
                        .ok_or_else(|| unsupported_view(range))?;
                    variant = 0;
                    delta
                }
                StaticProjection::Index(index) => {
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    index
                        .checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                StaticProjection::Subslice { from, len } => {
                    let element = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    let delta = from
                        .checked_mul(self.view_layout(element, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?;
                    ty = Ty::array(element, len);
                    delta
                }
            };
            offset = u64::checked_add(offset, delta).ok_or_else(|| unsupported_view(range))?;
        }
        Ok((offset, union_field))
    }

    pub(super) fn check_static_address(
        &mut self,
        id: flux_hir::ConstId,
        path: &[StaticProjection],
        target: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let base = self.view_layout(self.sigs.consts[id], range)?.align;
        let (offset, union_field) = self.static_path_layout(id, path, range)?;
        let align = if offset == 0 {
            base
        } else {
            base.min(1u64 << offset.trailing_zeros())
        };
        if align < self.view_layout(target, range)?.align {
            return Err(error(
                range,
                "unaligned reference or pointer read in constant".into(),
            ));
        }
        if union_field {
            // Alignment cannot establish that this union field has a value.
            // Raw addresses may be formed without this validation, but a
            // reference or a typed read must prove the selected storage.
            let value = self.eval_const(id)?;
            let value = project_static_value(self, self.sigs.consts[id], value, path, range)?;
            let stored = static_path_type(self.items, self.sigs, self.sigs.consts[id], path)
                .ok_or_else(|| unsupported_view(range))?;
            self.initialized(&value, stored, range)?;
        }
        Ok(())
    }

    /// Read the value a cast pointer views, without changing its allocation.
    /// Validates a reference to a scalar sequence without materializing every element.
    pub(super) fn validate_reference(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        if !self.validate_frame_sequence(pointer, target, range)? {
            self.pointer_value(pointer, source, target, range)?;
        }
        Ok(())
    }

    pub(super) fn validate_frame_sequence(
        &mut self,
        pointer: &Value,
        target: Ty,
        range: TextRange,
    ) -> Result<bool, EvalError> {
        if let Value::PointerOffset {
            pointer: base,
            offset,
            len,
            ..
        } = pointer
            && let Value::FramePointer { origin, .. } = base.as_ref()
            && let Some(pointee) = pointer_pointee(target)
            && let Some(element) = pointee.sequence_elem()
            && (element.as_int().is_some() || element.as_float().is_some())
            && let Some(count) = pointee.array_len().or(*len)
        {
            let layout = self.view_layout(element, range)?;
            let allocation = self.frame_allocation(*origin, range)?;
            let storage_ty = allocation.ty;
            let Value::Memory { bytes, .. } = &allocation.value else {
                unreachable!("frame allocations use bytes");
            };
            let bytes = bytes.clone();
            let size = count
                .checked_mul(layout.size)
                .filter(|&size| {
                    offset
                        .checked_add(size)
                        .is_some_and(|end| end <= bytes.byte_len())
                })
                .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()))?;
            if self.allocation_align(base, storage_ty, range)? < layout.align
                || offset % layout.align != 0
            {
                return Err(error(
                    range,
                    "unaligned reference or pointer read in constant".into(),
                ));
            }
            if bytes.relocation_overlapping(*offset, size).is_none()
                && bytes.all_initialized(*offset, size)
            {
                return Ok(true);
            }
            // Use the typed read for failures to preserve the first element's diagnostic.
        }
        Ok(false)
    }

    pub(super) fn pointer_value(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        self.pointer_value_at(pointer, source, target, None, range)
    }

    pub(super) fn pointer_value_at(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        alignment: Option<(u64, u64)>,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if let Value::PointerView {
            pointer,
            source,
            target: view,
        } = pointer
        {
            let target = if target == Ty::ERROR { *view } else { target };
            return self.pointer_value_at(pointer, *source, target, alignment, range);
        }
        if let Value::PointerOffset {
            pointer: base,
            source: allocation,
            offset,
            target: original,
            len,
        } = pointer
        {
            let target = if target == Ty::ERROR {
                *original
            } else {
                target
            };
            let to = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
            if self.is_runtime()
                && let (Value::RawAddr(address), Some(count), TyKind::Slice(element)) =
                    (base.as_ref(), *len, to.kind())
            {
                let layout = self.view_layout(element, range)?;
                let address = address.wrapping_add(*offset);
                if layout.size == 0
                    && !layout.uninhabited
                    && address != 0
                    && address % layout.align == 0
                {
                    return Ok(Value::ByteFill {
                        ty: Ty::array(element, count),
                        byte: 0,
                    });
                }
            }
            if *offset == 0
                && *len == Some(0)
                && let Value::RawAddr(address) = **base
                && (matches!(to.kind(), TyKind::Slice(_)) || (self.is_runtime() && to == Ty::STR))
                && address != 0
                && address % self.view_layout(to, range)?.align == 0
            {
                return Ok(Value::unit());
            }
            let from = self.allocation_type(base, *allocation, range)?;
            let (align, align_at) = match alignment {
                Some(alignment) => alignment,
                None => (self.view_layout(to, range)?.align, *offset),
            };
            if self.allocation_align(base, from, range)? < align || align_at % align != 0 {
                return Err(error(
                    range,
                    "unaligned reference or pointer read in constant".into(),
                ));
            }
            let stored = match base.as_ref() {
                Value::FramePointer { origin, .. } => {
                    self.frame_allocation(*origin, range)?.value.clone()
                }
                Value::Static(id) => self.static_value(*id, range)?,
                Value::Ref(value) if matches!(value.as_ref(), Value::Memory { .. }) => {
                    value.as_ref().clone()
                }
                _ => self.pointer_value(base, *allocation, *allocation, range)?,
            };
            let result = self.memory_view(&stored, from, *offset, to, *len, range, 0)?;
            if matches!(pointer_pointee(target).map(Ty::kind), Some(TyKind::Str))
                && str_value(&Value::Ref(Arc::new(result.clone()))).is_none()
            {
                return Err(error(range, "invalid utf-8 in constant reference".into()));
            }
            return Ok(result);
        }
        if self.is_runtime()
            && let Value::RawAddr(address) = pointer
        {
            let ty = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
            let layout = self.view_layout(ty, range)?;
            if *address == 0 {
                return Err(error(range, "null pointer dereference".into()));
            }
            if *address % layout.align != 0 {
                return Err(error(range, "misaligned read".into()));
            }
            if layout.size == 0 && !self.sigs.is_unsized(ty) {
                return self.zero_sized(ty, range);
            }
            return Err(error(
                range,
                "dereferencing a pointer without provenance".into(),
            ));
        }
        let value = match pointer {
            Value::FramePointer { origin, .. } => {
                self.frame_allocation(*origin, range)?.value.clone()
            }
            Value::Ref(value) | Value::InteriorRef(value) => (**value).clone(),
            Value::Static(_) | Value::StaticPart { .. } => {
                if let Value::StaticPart { id, path } = pointer
                    && let Some(target) = pointer_pointee(target)
                {
                    self.check_static_address(*id, path, target, range)?;
                }
                let value = match pointer {
                    Value::Static(id) => self.static_value(*id, range)?,
                    Value::StaticPart { id, path } => self.static_value_at(*id, path, range)?.0,
                    _ => unreachable!(),
                };
                let value = self.read_marker(value, range)?;
                // Read through a projection, with no view to check.
                if source == Ty::ERROR {
                    return Ok(value);
                }
                value
            }
            _ => return Err(unsupported_view(range)),
        };
        let mut from = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
        let to = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
        let mut metadata = None;
        // A wide pointer retains its original element-count metadata. The
        // structural value supplies that count, not an inferred byte length.
        if let Value::Aggregate(fields) = &value {
            let len = fields.len() as u64;
            from = match from.kind() {
                TyKind::Slice(elem) => Ty::array(elem, len),
                TyKind::Str | TyKind::CStr => Ty::array(Ty::int(IntTy::U8), len),
                _ => from,
            };
            if self
                .sigs
                .is_unsized(pointer_pointee(source).unwrap_or(Ty::ERROR))
            {
                metadata = Some(len);
            }
        }
        let stored = self.view_layout(from, range)?;
        let viewed = self.view_layout(to, range)?;
        if !stored.exact || self.allocation_align(pointer, from, range)? < viewed.align {
            return Err(unsupported_view(range));
        }
        let result = self.memory_view(&value, from, 0, to, metadata, range, 0)?;
        if matches!(pointer_pointee(target).map(Ty::kind), Some(TyKind::Str))
            && str_value(&Value::Ref(Arc::new(result.clone()))).is_none()
        {
            return Err(error(range, "invalid utf-8 in constant reference".into()));
        }
        Ok(result)
    }

    /// Interpret a length-metadata view without changing its allocation.
    /// Field offsets include the prefix before a struct's unsized tail.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn memory_view(
        &mut self,
        value: &Value,
        from: Ty,
        offset: u64,
        to: Ty,
        len: Option<u64>,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        match to.kind() {
            TyKind::Slice(element) => {
                let count = len.ok_or_else(|| unsupported_view(range))?;
                let ty = Ty::array(element, count);
                if self.is_runtime() {
                    let layout = self.view_layout(element, range)?;
                    if layout.size == 0
                        && !layout.uninhabited
                        && offset <= self.view_layout(from, range)?.size
                    {
                        return Ok(Value::ByteFill { ty, byte: 0 });
                    }
                }
                self.memory_value(value, from, offset, ty, range, depth + 1)
            }
            TyKind::CStr => {
                let count = len.ok_or_else(|| unsupported_view(range))?;
                let result = self.memory_value(
                    value,
                    from,
                    offset,
                    Ty::array(Ty::int(IntTy::U8), count),
                    range,
                    depth + 1,
                )?;
                let Value::Aggregate(bytes) = &result else {
                    return Err(unsupported_view(range));
                };
                if bytes.is_empty()
                    || bytes.iter().enumerate().any(|(index, byte)| {
                        !matches!(byte, Value::Int { bits, ty: IntTy::U8 }
                        if (*bits == 0) == (index + 1 == bytes.len()))
                    })
                {
                    return Err(error(
                        range,
                        "invalid nul-terminated constant reference".into(),
                    ));
                }
                Ok(result)
            }
            TyKind::Str => {
                let result = self.memory_value(
                    value,
                    from,
                    offset,
                    Ty::array(
                        Ty::int(IntTy::U8),
                        len.ok_or_else(|| unsupported_view(range))?,
                    ),
                    range,
                    depth + 1,
                )?;
                if str_value(&Value::Ref(Arc::new(result.clone()))).is_none() {
                    return Err(error(range, "invalid utf-8 in constant reference".into()));
                }
                Ok(result)
            }
            TyKind::Adt(..) if self.sigs.metadata(to) == flux_ty::Metadata::Length => {
                let len = len.ok_or_else(|| unsupported_view(range))?;
                let layout = self.view_layout(to, range)?;
                let start = offset;
                let end = self.length_view_end(to, start, len, range)?;
                let stored = self.view_layout(from, range)?;
                if !stored.exact || end > stored.size {
                    return Err(error(
                        range,
                        "constant pointer read is out of bounds".into(),
                    ));
                }
                let fields =
                    flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
                let crate::layout::Shape::Struct(offsets) = &layout.shape else {
                    return Err(unsupported_view(range));
                };
                if offsets.len() != fields.len() {
                    return Err(unsupported_view(range));
                }
                let mut values = Vec::with_capacity(fields.len());
                for (&field, &relative) in fields.iter().zip(offsets) {
                    let offset = start
                        .checked_add(relative)
                        .ok_or_else(|| unsupported_view(range))?;
                    values.push(self.memory_view(
                        value,
                        from,
                        offset,
                        field,
                        Some(len),
                        range,
                        depth + 1,
                    )?);
                }
                Ok(Value::Aggregate(values.into()))
            }
            _ => self.memory_value(value, from, offset, to, range, depth),
        }
    }

    /// Compute the whole DST extent, including padding after its tail. The
    /// metadata counts tail elements, independently of any fixed fields.
    pub(super) fn length_view_end(
        &mut self,
        mut ty: Ty,
        start: u64,
        len: u64,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        let align = self.view_layout(ty, range)?.align;
        let mut prefix = 0_u64;
        for _ in 0..=DEPTH_LIMIT {
            let layout = self.view_layout(ty, range)?;
            if !layout.exact {
                return Err(unsupported_view(range));
            }
            let stride = match (&layout.shape, ty.kind()) {
                (crate::layout::Shape::Struct(offsets), TyKind::Adt(..)) => {
                    let (&offset, &tail) = offsets
                        .last()
                        .zip(flux_solve::fields(self.sigs, ty).and_then(|fields| fields.last()))
                        .ok_or_else(|| unsupported_view(range))?;
                    prefix = prefix
                        .checked_add(offset)
                        .ok_or_else(|| unsupported_view(range))?;
                    ty = tail;
                    continue;
                }
                (
                    crate::layout::Shape::Array { stride, .. },
                    TyKind::Slice(_) | TyKind::Str | TyKind::CStr,
                ) => *stride,
                _ => return Err(unsupported_view(range)),
            };
            return len
                .checked_mul(stride)
                .and_then(|bytes| prefix.checked_add(bytes))
                .and_then(|size| size.checked_add(align - 1))
                .and_then(|size| start.checked_add(size & !(align - 1)))
                .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()));
        }
        Err(unsupported_view(range))
    }

    /// Interpret initialized typed storage at a byte offset. Pointer values
    /// remain symbolic: their addresses are never converted to integer bits.
    pub(super) fn memory_value(
        &mut self,
        value: &Value,
        from: Ty,
        offset: u64,
        to: Ty,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        self.steps += 1;
        if self.steps > STEP_LIMIT && !self.is_runtime() {
            return Err(error(
                range,
                "constant evaluation is taking a long time".into(),
            ));
        }
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        let from = flux_solve::traits::normalize(self.items, self.sigs, &[], from);
        let to = flux_solve::traits::normalize(self.items, self.sigs, &[], to);
        let stored = self.view_layout(from, range)?;
        let viewed = self.view_layout(to, range)?;
        if !stored.exact || !viewed.exact {
            return Err(unsupported_view(range));
        }
        if viewed.uninhabited {
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        let end = offset
            .checked_add(viewed.size)
            .filter(|&end| end <= stored.size)
            .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()))?;
        if let Value::Memory { bytes, .. } = value {
            if offset == 0 && from == to && self.maybe_uninit_array(to) {
                return Ok(value.clone());
            }
            return self.decode_bytes(bytes, offset, to, range, depth);
        }
        if let Value::ByteFill { byte, .. } = *value {
            return self.decode_byte_fill(to, byte, range, depth);
        }
        if offset == 0 && from == to {
            let mut value = self.read_marker(value.clone(), range)?;
            self.materialize_storage(&mut value, to, range)?;
            self.initialized(&value, to, range)?;
            return Ok(value);
        }
        if let Value::UnionBytes(bytes) = value {
            let element = Ty::int(IntTy::U8);
            let ty = Ty::array(element, bytes.len() as u64);
            let value = Value::Aggregate(
                bytes
                    .iter()
                    .map(|&byte| Value::Int {
                        bits: u128::from(byte),
                        ty: IntTy::U8,
                    })
                    .collect(),
            );
            return self.memory_value(&value, ty, offset, to, range, depth + 1);
        }
        if let Value::Uninit(ty) = value {
            if self.maybe_uninit(*ty) && viewed.size == 0 {
                return self.zero_sized(to, range);
            }
            let expanded = self.expand_storage(*ty, range)?;
            return self.memory_value(&expanded, from, offset, to, range, depth + 1);
        }
        if offset == 0 && from.is_pointer() && to.is_pointer() {
            if let TyKind::Ref(mutability, pointee) = to.kind() {
                self.validate_ref_transmute(value, from, mutability, pointee, range)?;
            }
            return Ok(pointer_view(value.clone(), from, to));
        }
        if let Value::Union { field, value } = value {
            let fields =
                flux_solve::fields(self.sigs, from).ok_or_else(|| unsupported_view(range))?;
            let &ty = fields
                .get(*field as usize)
                .ok_or_else(|| unsupported_view(range))?;
            return self.memory_value(value, ty, offset, to, range, depth + 1);
        }
        if stored.size <= MAX_ELEMENTS
            && (matches!(stored.shape, crate::layout::Shape::Enum { .. })
                || matches!(viewed.shape, crate::layout::Shape::Enum { .. }))
        {
            return self.reinterpret_bytes(value, from, stored.size, offset, to, range);
        }
        let bits = match value {
            Value::Float { bits, .. } if from.as_float().is_some() => Some(u128::from(*bits)),
            Value::Int { bits, .. } if from.scalar_int().is_some() => Some(*bits),
            Value::Bool(b) if from == Ty::BOOL => Some(u128::from(*b)),
            Value::RawAddr(address) if from.is_pointer() => Some(u128::from(*address)),
            _ => None,
        };
        if let Some(bits) = bits
            && offset < 16
        {
            let bits = bits >> (offset * 8);
            if let Some(ty) = to.as_float() {
                return Ok(Value::Float {
                    bits: bits as u64
                        & if ty.bits() == 32 {
                            u32::MAX as u64
                        } else {
                            u64::MAX
                        },
                    ty,
                });
            }
            if matches!(to.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee)) {
                return Ok(Value::RawAddr(truncate(bits, IntTy::Usize) as u64));
            }
            if let Some(int) = to.scalar_int() {
                let bits = truncate(bits, int);
                if to == Ty::CHAR && char::from_u32(bits as u32).is_none() {
                    return Err(error(range, "invalid char in constant value".into()));
                }
                return Ok(Value::Int { bits, ty: int });
            }
            if to == Ty::BOOL {
                return match bits & 0xff {
                    0 => Ok(Value::Bool(false)),
                    1 => Ok(Value::Bool(true)),
                    _ => Err(error(range, "invalid bool in constant value".into())),
                };
            }
        }
        // Descend into a source field only when the complete read lies in
        // that field. Padding and reads spanning unrelated fields are not
        // synthesized as initialized bytes.
        match value {
            Value::Aggregate(fields) if matches!(from.kind(), TyKind::Array(..)) => {
                let elem = from.sequence_elem().unwrap();
                let stride = self.view_layout(elem, range)?.size;
                if let Some(index) = offset.checked_div(stride) {
                    let within = offset % stride;
                    if viewed.size <= stride - within
                        && let Some(field) = fields.get(index as usize)
                    {
                        return self.memory_value(field, elem, within, to, range, depth + 1);
                    }
                }
            }
            Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                let variant = match value {
                    Value::Variant { index, .. } => *index,
                    _ => 0,
                };
                let index = self.memory_fields(from, variant, range)?;
                let next = index.partition_point(|field| field.at <= offset);
                if let Some(field) = next.checked_sub(1).and_then(|i| index.get(i))
                    && end <= field.end
                    && let Some(value) = fields.get(field.index as usize)
                {
                    return self.memory_value(
                        value,
                        field.ty,
                        offset - field.at,
                        to,
                        range,
                        depth + 1,
                    );
                }
            }
            _ => {}
        }
        if let TyKind::Adt(adt, _) = to.kind()
            && self.sigs.unions.contains(&adt.strukt)
        {
            let fields =
                flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
            for (field, &ty) in fields.iter().enumerate() {
                if matches!(ty.kind(), TyKind::Array(element, _) if element == Ty::int(IntTy::U8))
                    && self.view_layout(ty, range)?.size == viewed.size
                {
                    let value = self.memory_value(value, from, offset, ty, range, depth + 1)?;
                    return Ok(Value::Union {
                        field: field as u32,
                        value: Arc::new(value),
                    });
                }
            }
            // A union can contain byte patterns that are invalid for every
            // field. Validate a field only when the program reads it.
            let element = Ty::int(IntTy::U8);
            let ty = Ty::array(element, viewed.size);
            let Value::Aggregate(bytes) =
                self.memory_value(value, from, offset, ty, range, depth + 1)?
            else {
                return Err(unsupported_view(range));
            };
            let bytes = bytes
                .iter()
                .map(|value| match value {
                    Value::Int {
                        bits,
                        ty: IntTy::U8,
                    } => Ok(*bits as u8),
                    _ => Err(unsupported_view(range)),
                })
                .collect::<Result<Arc<[_]>, _>>()?;
            return Ok(Value::UnionBytes(bytes));
        }
        // Assemble a scalar only from individually initialized bytes. Reads
        // across padding or symbolic pointer relocations still fail.
        if viewed.size > 1
            && (to.scalar_int().is_some()
                || to.as_float().is_some()
                || matches!(to.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee)))
        {
            let mut bits = 0;
            for i in 0..viewed.size {
                let byte = self.memory_value(
                    value,
                    from,
                    offset + i,
                    Ty::int(IntTy::U8),
                    range,
                    depth + 1,
                )?;
                let Value::Int { bits: byte, .. } = byte else {
                    return Err(unsupported_view(range));
                };
                bits |= byte << (i * 8);
            }
            if let Some(ty) = to.as_float() {
                return Ok(Value::Float {
                    bits: bits as u64,
                    ty,
                });
            }
            if let Some(int) = to.scalar_int() {
                if to == Ty::CHAR && char::from_u32(bits as u32).is_none() {
                    return Err(error(range, "invalid char in constant value".into()));
                }
                return Ok(Value::Int {
                    bits: truncate(bits, int),
                    ty: int,
                });
            }
            return Ok(Value::RawAddr(bits as u64));
        }
        match to.kind() {
            TyKind::Array(elem, len) => {
                let len = len
                    .as_usize()
                    .filter(|&len| len <= MAX_ELEMENTS)
                    .ok_or_else(|| unsupported_view(range))?;
                let stride = self.view_layout(elem, range)?.size;
                self.charge_view(len, range)?;
                let mut fields = Vec::with_capacity(len as usize);
                for i in 0..len {
                    fields.push(self.memory_value(
                        value,
                        from,
                        offset + stride * i,
                        elem,
                        range,
                        depth + 1,
                    )?);
                }
                Ok(Value::Aggregate(fields.into()))
            }
            TyKind::Tuple(_) | TyKind::Adt(..) => {
                let types =
                    flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
                if matches!(to.kind(), TyKind::Adt(adt, _) if flux_solve::variants(self.sigs, to).is_some() || self.sigs.unions.contains(&adt.strukt))
                {
                    return Err(unsupported_view(range));
                }
                self.charge_view(types.len() as u64, range)?;
                let mut fields = Vec::with_capacity(types.len());
                for (i, &ty) in types.iter().enumerate() {
                    fields.push(self.memory_value(
                        value,
                        from,
                        offset + viewed.field_offset(0, i as u32),
                        ty,
                        range,
                        depth + 1,
                    )?);
                }
                self.validate_lang_value(to, &fields, range)?;
                Ok(Value::Aggregate(fields.into()))
            }
            _ => Err(unsupported_view(range)),
        }
    }

    pub(super) fn charge_view(&mut self, fields: u64, range: TextRange) -> Result<(), EvalError> {
        if self.is_runtime() && fields <= MAX_ELEMENTS {
            return Ok(());
        }
        self.view_nodes = self
            .view_nodes
            .checked_add(fields)
            .filter(|&nodes| nodes <= MAX_ELEMENTS)
            .ok_or_else(|| {
                error(
                    range,
                    "constant pointer view has too many fields to evaluate".into(),
                )
            })?;
        Ok(())
    }

    pub(super) fn view_layout(
        &mut self,
        ty: Ty,
        range: TextRange,
    ) -> Result<Rc<crate::layout::Layout>, EvalError> {
        let ty = if ty.has_aliases() {
            flux_solve::traits::normalize(self.items, self.sigs, &[], ty)
        } else {
            ty
        };
        if let Some(layout) = self.view_layouts.get(&ty) {
            return Ok(layout.clone());
        }
        let layout = Rc::new(self.layout_of(ty, range)?);
        self.view_layouts.insert(ty, layout.clone());
        Ok(layout)
    }

    pub(super) fn memory_fields(
        &mut self,
        ty: Ty,
        variant: u32,
        range: TextRange,
    ) -> Result<Rc<[MemoryField]>, EvalError> {
        if let Some(index) = self.view_fields.get(&(ty, variant)) {
            return Ok(index.clone());
        }
        let layout = self.view_layout(ty, range)?;
        let types = flux_solve::variant_fields(self.sigs, ty, variant).unwrap_or_default();
        let mut fields = Vec::with_capacity(types.len());
        for (i, &ty) in types.iter().enumerate() {
            let at = layout.field_offset(variant, i as u32);
            let size = self.view_layout(ty, range)?.size;
            if size != 0 {
                let end = at
                    .checked_add(size)
                    .ok_or_else(|| unsupported_view(range))?;
                fields.push(MemoryField {
                    at,
                    end,
                    index: i as u32,
                    ty,
                });
            }
        }
        fields.sort_unstable_by_key(|field| field.at);
        let fields: Rc<[_]> = fields.into();
        self.view_fields.insert((ty, variant), fields.clone());
        Ok(fields)
    }

    pub(super) fn validate_lang_fields(
        &mut self,
        strukt: flux_hir::StructId,
        fields: &[Value],
        range: TextRange,
    ) -> Result<(), EvalError> {
        let lang = |name| flux_solve::is_lang_struct(self.items, strukt, name);
        if lang("non_null")
            && fields
                .first()
                .and_then(|value| self.pointer_is_null(value, range))
                == Some(true)
        {
            return Err(error(range, "null pointer in `NonNull` constant".into()));
        }
        if (flux_ty::nonzero_integer(self.items, strukt).is_some() || lang("nonzero"))
            && matches!(fields.first(), Some(Value::Int { bits: 0, .. }))
        {
            let name = self.items.structs[strukt].name;
            return Err(error(range, format!("zero in `{name}` constant")));
        }
        if lang("alignment") {
            let Some(Value::Int { bits, .. }) = fields.first() else {
                return Err(unsupported_view(range));
            };
            if !bits.is_power_of_two() || *bits > (1u128 << 63) {
                return Err(error(range, "invalid alignment in constant value".into()));
            }
        }
        Ok(())
    }

    pub(super) fn validate_lang_value(
        &mut self,
        ty: Ty,
        fields: &[Value],
        range: TextRange,
    ) -> Result<(), EvalError> {
        if let TyKind::Adt(adt, _) = ty.kind() {
            self.validate_lang_fields(adt.strukt, fields, range)?;
        }
        if !self.is_runtime()
            && let Some(pointee) = flux_solve::box_pointee(ty)
        {
            let layout = self.view_layout(pointee, range)?;
            // There is no const heap allocator here. A nonempty Box cannot
            // acquire ownership of promoted/read-only data by changing types.
            if !layout.exact || layout.size != 0 {
                return Err(unsupported_view(range));
            }
            let mut pointer = fields.first().ok_or_else(|| unsupported_view(range))?;
            while let Value::Aggregate(fields) = pointer {
                pointer = fields.first().ok_or_else(|| unsupported_view(range))?;
            }
            match pointer {
                Value::RawAddr(address) if *address != 0 && address % layout.align == 0 => {}
                Value::Ref(_) | Value::Static(_) | Value::StaticPart { .. } => {}
                Value::PointerView { source, .. } => {
                    let stored = pointer_pointee(*source).ok_or_else(|| unsupported_view(range))?;
                    let align = match stored.kind() {
                        TyKind::Slice(elem) => self.view_layout(elem, range)?.align,
                        TyKind::Str => 1,
                        _ => self.view_layout(stored, range)?.align,
                    };
                    if align < layout.align {
                        return Err(unsupported_view(range));
                    }
                }
                _ => return Err(unsupported_view(range)),
            }
        }
        Ok(())
    }

    pub(super) fn validate_ref_transmute(
        &mut self,
        value: &Value,
        from: Ty,
        mutability: flux_ty::Mutability,
        pointee: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        if mutability == flux_ty::Mutability::Mut && !self.is_runtime() {
            return Err(unsupported_view(range));
        }
        let (base, source, ptr_offset) = self.pointer_origin(value.clone(), from, range)?;
        if matches!(base, Value::RawAddr(_)) {
            return Err(unsupported_view(range));
        }
        let alloc_ty = self.allocation_type(&base, source, range)?;
        let alloc_layout = self.view_layout(alloc_ty, range)?;
        let alloc_align = self.allocation_align(&base, alloc_ty, range)?;
        if !self.sigs.is_unsized(pointee) {
            let pointee_layout = self.view_layout(pointee, range)?;
            if alloc_layout.exact
                && ptr_offset
                    .checked_add(pointee_layout.size)
                    .is_none_or(|end| end > alloc_layout.size)
            {
                return Err(error(
                    range,
                    "constant pointer read is out of bounds".into(),
                ));
            }
            if alloc_align < pointee_layout.align || ptr_offset % pointee_layout.align != 0 {
                return Err(error(range, "unaligned pointer transmute".into()));
            }
            if mutability == flux_ty::Mutability::Mut {
                self.validate_mutable_ref_base(&base, ptr_offset, pointee_layout.size, range)?;
            }
        } else {
            match self.sigs.metadata(pointee) {
                flux_ty::Metadata::Length => {
                    let discriminants = self.layout_discriminants(pointee, range)?;
                    let layouts =
                        crate::layout::Layouts::new(self.items, self.sigs, &discriminants);
                    if let Some((prefix, stride, align)) = layouts.length_layout(pointee) {
                        if alloc_align < align || ptr_offset % align != 0 {
                            return Err(error(range, "unaligned pointer transmute".into()));
                        }
                        if let Ok(len) = self.slice_pointer_len(value, from, range) {
                            let total = stride
                                .checked_mul(len)
                                .and_then(|n| prefix.checked_add(n))
                                .ok_or_else(|| {
                                    error(range, "constant pointer read is out of bounds".into())
                                })?;
                            if alloc_layout.exact
                                && ptr_offset
                                    .checked_add(total)
                                    .is_none_or(|end| end > alloc_layout.size)
                            {
                                return Err(error(
                                    range,
                                    "constant pointer read is out of bounds".into(),
                                ));
                            }
                            if mutability == flux_ty::Mutability::Mut {
                                self.validate_mutable_ref_base(&base, ptr_offset, total, range)?;
                            }
                        }
                    }
                }
                flux_ty::Metadata::VTable => {
                    let mut inner = value;
                    while let Value::PointerView { pointer, .. } = inner {
                        inner = pointer;
                    }
                    if let Value::DynPointer { concrete, .. } = inner {
                        let concrete_layout = self.view_layout(*concrete, range)?;
                        if alloc_layout.exact
                            && ptr_offset
                                .checked_add(concrete_layout.size)
                                .is_none_or(|end| end > alloc_layout.size)
                        {
                            return Err(error(
                                range,
                                "constant pointer read is out of bounds".into(),
                            ));
                        }
                        if alloc_align < concrete_layout.align
                            || ptr_offset % concrete_layout.align != 0
                        {
                            return Err(error(range, "unaligned pointer transmute".into()));
                        }
                        if mutability == flux_ty::Mutability::Mut {
                            self.validate_mutable_ref_base(
                                &base,
                                ptr_offset,
                                concrete_layout.size,
                                range,
                            )?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn validate_mutable_ref_base(
        &mut self,
        base: &Value,
        offset: u64,
        size: u64,
        range: TextRange,
    ) -> Result<(), EvalError> {
        match base {
            Value::FramePointer { .. } => {
                if Self::frame_write_origin(base, offset, size).is_none() {
                    return Err(error(
                        range,
                        "mutable reference requires writable storage".into(),
                    ));
                }
                Ok(())
            }
            Value::Static(id) => {
                let id = self.runtime_linked_static(*id);
                let ty = self.sigs.consts[id];
                if !self.items.consts[id].is_static_mut() {
                    let storage = self.static_value(id, range)?;
                    if !self.within_interior_mutability(ty, Some(&storage), offset, size, range)? {
                        return Err(error(range, "writing to read-only memory".into()));
                    }
                }
                Ok(())
            }
            _ => Err(error(
                range,
                "mutable reference requires writable storage".into(),
            )),
        }
    }

    pub(super) fn projected_value(
        &mut self,
        locals: &[Option<Value>],
        value: &Value,
        projection: &[ProjectionElem],
        root: Ty,
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let indexed = matches!(
            projection.last(),
            Some(ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. })
        );
        let runtime = self.is_runtime();
        if (runtime || indexed)
            && let Some(deref) = projection
                .iter()
                .rposition(|elem| *elem == ProjectionElem::Deref)
            && deref + 1 < projection.len()
        {
            let root = root.subst(generics);
            let prefix = &projection[..deref];
            let source = self.projection_type(root, prefix);
            if let TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee) = source.kind()
                && (runtime && matches!(source.kind(), TyKind::RawPtr(..))
                    || indexed
                        && deref + 2 == projection.len()
                        && pointee.sequence_elem().is_some()
                        && matches!(source.kind(), TyKind::Ref(..)))
            {
                // Load the projected element without decoding the rest of its allocation.
                let pointer = self.projected_value(locals, value, prefix, root, &[], range)?;
                if (matches!(source.kind(), TyKind::RawPtr(..)) || Self::is_frame_pointer(&pointer))
                    && let (base, _, offset) =
                        self.pointer_origin(pointer.clone(), source, range)?
                    && !matches!(base, Value::RawAddr(_))
                {
                    let align = self.view_layout(pointee, range)?.align;
                    let target = self.projection_type(root, projection);
                    let target = Ty::raw_ptr(flux_ty::Mutability::Not, target);
                    let address = self.projected_address(
                        pointer,
                        source,
                        &projection[deref + 1..],
                        locals,
                        target,
                        range,
                    )?;
                    return self.pointer_value_at(
                        &address,
                        target,
                        target,
                        Some((align, offset)),
                        range,
                    );
                }
            }
        }
        if self.is_runtime()
            && matches!(value, Value::RawAddr(_))
            && projection.first() == Some(&ProjectionElem::Deref)
        {
            let root = root.subst(generics);
            let value = self.pointer_value(value, root, root, range)?;
            let pointee = self.projection_type(root, &projection[..1]);
            return self.projected_value(locals, &value, &projection[1..], pointee, &[], range);
        }
        if self.is_runtime()
            && projection.contains(&ProjectionElem::BoxDeref)
            && let Some(deref) = projection
                .iter()
                .rposition(|elem| matches!(elem, ProjectionElem::Deref | ProjectionElem::BoxDeref))
        {
            let root = root.subst(generics);
            let prefix = &projection[..deref];
            let source = self.projection_type(root, prefix);
            let pointer = self.projected_value(locals, value, prefix, root, &[], range)?;
            let (pointer, source) = self.runtime_place_pointer(pointer, source, range)?;
            let alignment = if deref + 1 < projection.len() {
                let pointee = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
                let align = self.view_layout(pointee, range)?.align;
                let (_, _, offset) = self.pointer_origin(pointer.clone(), source, range)?;
                Some((align, offset))
            } else {
                None
            };
            let target = self.projection_type(root, projection);
            let target = Ty::raw_ptr(flux_ty::Mutability::Not, target);
            let pointer = self.projected_address(
                pointer,
                source,
                &projection[deref + 1..],
                locals,
                target,
                range,
            )?;
            return self.pointer_value_at(&pointer, target, target, alignment, range);
        }
        if let Value::Memory { ty, .. } = value {
            let ty = *ty;
            if projection.is_empty() && self.maybe_uninit_array(ty) {
                return Ok(value.clone());
            }
            let first_deref = projection
                .iter()
                .position(|p| *p == ProjectionElem::Deref)
                .unwrap_or(projection.len());
            let prefix = &projection[..first_deref];
            let target_ty = self.projection_type(ty, prefix);
            let mutable = flux_ty::Mutability::Not;
            let source = Ty::raw_ptr(mutable, ty);
            let target = Ty::raw_ptr(mutable, target_ty);
            let address = self.projected_address(
                Value::Ref(Arc::new(value.clone())),
                source,
                prefix,
                locals,
                target,
                range,
            )?;
            let value = if self.is_runtime()
                && let Value::PointerOffset { offset, len, .. } = address
            {
                // Loading a field by value uses the aggregate's alignment.
                self.memory_view(value, ty, offset, target_ty, len, range, 0)?
            } else {
                self.pointer_value(&address, target, target, range)?
            };
            if first_deref == projection.len() {
                return Ok(value);
            }
            return self.projected_value(
                locals,
                &value,
                &projection[first_deref..],
                target_ty,
                &[],
                range,
            );
        }
        let mut reader = |value: &Value, read, range| match read {
            ProjectionRead::Pointer(source, target) => match value {
                Value::Uninit(ty) => self.expand_storage(*ty, range),
                Value::ByteFill { ty, byte } => self.expand_byte_fill(*ty, *byte, range),
                _ => self.pointer_value(value, source, target, range),
            },
            ProjectionRead::UnionField { field, remaining } => {
                let prefix = &projection[..projection.len() - remaining];
                let ty = self.projection_type(root.subst(generics), prefix);
                self.read_union_field(value, ty, field, range)
            }
        };
        let value = project_with_reader(
            locals,
            value,
            projection,
            range,
            &mut BorrowOrigin::default(),
            &mut reader,
        )?;
        self.read_marker(value, range)
    }

    pub(super) fn projection_type(&self, root: Ty, prefix: &[ProjectionElem]) -> Ty {
        let mut place = crate::PlaceTy::from(root);
        for &elem in prefix {
            place.ty = flux_solve::traits::normalize(self.items, self.sigs, &[], place.ty);
            place = place.project(elem, self.sigs);
        }
        flux_solve::traits::normalize(self.items, self.sigs, &[], place.ty)
    }

    pub(super) fn read_union_field(
        &mut self,
        value: &Value,
        union: Ty,
        field: u32,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let fields = flux_solve::fields(self.sigs, union).ok_or_else(|| unsupported_view(range))?;
        let target = *fields
            .get(field as usize)
            .ok_or_else(|| unsupported_view(range))?;
        if matches!(value, Value::UnionBytes(_) | Value::Memory { .. }) {
            return self.memory_value(value, union, 0, target, range, 0);
        }
        let Value::Union {
            field: active,
            value,
        } = value
        else {
            return Err(unsupported_view(range));
        };
        let source = *fields
            .get(*active as usize)
            .ok_or_else(|| unsupported_view(range))?;
        if self.view_layout(source, range)?.size < self.view_layout(target, range)?.size {
            return Err(error(
                range,
                "read of uninitialized bytes in union field".into(),
            ));
        }
        self.memory_value(value, source, 0, target, range, 0)
    }

    pub(super) fn static_value_at(
        &mut self,
        id: ConstId,
        path: &[StaticProjection],
        range: TextRange,
    ) -> Result<(Value, Ty), EvalError> {
        let base = self.sigs.consts[id];
        let ty = static_path_type(self.items, self.sigs, base, path)
            .ok_or_else(|| unsupported_view(range))?;
        self.check_static_address(id, path, ty, range)?;
        let value = self.static_value(id, range)?;
        let projected = if matches!(value, Value::Memory { .. }) {
            let (offset, _) = self.static_path_layout(id, path, range)?;
            self.memory_value(&value, base, offset, ty, range, 0)?
        } else {
            project_static_value(self, base, value, path, range)?
        };
        Ok((projected, ty))
    }

    /// Slice an existing constant reference while retaining static allocation
    /// identity and transient frame provenance.
    pub(super) fn subslice_value(
        &mut self,
        value: Value,
        start: usize,
        end: usize,
        source_ty: Ty,
        mutable: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let static_origin = match &value {
            Value::Static(id) => Some((*id, Vec::new())),
            Value::StaticPart { id, path } => Some((*id, path.to_vec())),
            _ => None,
        };
        if let Some((id, mut path)) = static_origin {
            let len = static_path_type(self.items, self.sigs, self.sigs.consts[id], &path)
                .and_then(Ty::array_len)
                .ok_or_else(|| error(range, "static slice metadata is not supported yet".into()))?
                as usize;
            if start > end || end > len {
                return Err(error(range, "constant subslice is out of bounds".into()));
            }
            if mutable {
                return Err(error(
                    range,
                    "mutable references in constants are not supported yet".into(),
                ));
            }
            path.push(StaticProjection::Subslice {
                from: start as u64,
                len: (end - start) as u64,
            });
            return Ok(Value::StaticPart {
                id,
                path: path.into(),
            });
        }
        let pointee = pointer_pointee(source_ty).ok_or_else(|| unsupported_view(range))?;
        let element = pointee
            .sequence_elem()
            .or_else(|| (pointee == Ty::STR).then_some(Ty::int(IntTy::U8)))
            .ok_or_else(|| unsupported_view(range))?;
        let count = self.slice_pointer_len(&value, source_ty, range)?;
        if start > end || end as u64 > count {
            return Err(error(range, "constant subslice is out of bounds".into()));
        }
        let (pointer, source, offset) = self.pointer_origin(value, source_ty, range)?;
        let size = self.view_layout(element, range)?.size;
        let delta = (start as u64)
            .checked_mul(size)
            .ok_or_else(|| unsupported_view(range))?;
        let offset = offset
            .checked_add(delta)
            .ok_or_else(|| unsupported_view(range))?;
        if mutable && start != end && (!self.is_runtime() || size != 0) {
            let bytes = ((end - start) as u64)
                .checked_mul(size)
                .ok_or_else(|| unsupported_view(range))?;
            if Self::frame_write_origin(&pointer, offset, bytes).is_none() {
                return Err(error(
                    range,
                    "mutable references in constants are not supported yet".into(),
                ));
            }
        }
        let target = Ty::new(TyKind::Ref(
            if mutable {
                flux_ty::Mutability::Mut
            } else {
                flux_ty::Mutability::Not
            },
            if pointee == Ty::STR {
                Ty::STR
            } else {
                Ty::new(TyKind::Slice(element))
            },
        ));
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset,
            target,
            len: Some((end - start) as u64),
        })
    }

    /// Attach length metadata to a raw pointer. Check allocation bounds and
    /// reference validity only when actually constructing a reference.
    pub(super) fn slice_from_pointer(
        &mut self,
        mut value: Value,
        pointer_ty: Ty,
        len: u64,
        result_ty: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if matches!(result_ty.kind(), TyKind::RawPtr(..)) {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            return Ok(Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: result_ty,
                len: Some(len),
            });
        }
        let element = pointer_pointee(result_ty)
            .and_then(Ty::sequence_elem)
            .ok_or_else(|| unsupported_view(range))?;
        let mutable = matches!(result_ty.kind(), TyKind::Ref(flux_ty::Mutability::Mut, _));
        if let Value::RawAddr(address) = value
            && (len == 0
                || self.is_runtime() && {
                    let layout = self.view_layout(element, range)?;
                    layout.size == 0 && !layout.uninhabited
                })
        {
            if matches!(result_ty.kind(), TyKind::Ref(..))
                && (address == 0 || address % self.view_layout(element, range)?.align != 0)
            {
                return Err(error(
                    range,
                    "empty constant slice requires a non-null aligned address".into(),
                ));
            }
            return Ok(Value::PointerOffset {
                pointer: Arc::new(value),
                source: pointer_ty,
                offset: 0,
                target: result_ty,
                len: Some(len),
            });
        }
        let mut stored = pointer_pointee(pointer_ty);
        while let Value::PointerView {
            pointer, source, ..
        } = value
        {
            stored = pointer_pointee(source);
            value = (*pointer).clone();
        }
        if matches!(value, Value::PointerOffset { .. }) {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            if self.is_runtime()
                && let Value::RawAddr(address) = pointer
            {
                return self.slice_from_pointer(
                    Value::RawAddr(address.wrapping_add(offset)),
                    pointer_ty,
                    len,
                    result_ty,
                    range,
                );
            }
            let storage = self.allocation_type(&pointer, source, range)?;
            let size = self.view_layout(storage, range)?.size;
            let bytes = len
                .checked_mul(self.view_layout(element, range)?.size)
                .filter(|&n| n <= i64::MAX as u64)
                .ok_or_else(|| error(range, "constant raw slice size overflows isize".into()))?;
            if offset.checked_add(bytes).is_none_or(|end| end > size) {
                return Err(error(range, "constant raw slice is out of bounds".into()));
            }
            if mutable
                && len != 0
                && (!self.is_runtime() || bytes != 0)
                && Self::frame_write_origin(&pointer, offset, bytes).is_none()
            {
                return Err(error(
                    range,
                    "constant mutable slices require writable local storage".into(),
                ));
            }
            let view = Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: result_ty,
                len: Some(len),
            };
            if matches!(result_ty.kind(), TyKind::Ref(..)) {
                self.validate_reference(&view, result_ty, result_ty, range)?;
            }
            return Ok(view);
        }
        stored = match &value {
            Value::Static(id) => Some(self.sigs.consts[*id]),
            Value::StaticPart { id, path } => {
                static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
            }
            _ => stored,
        };
        let (stored_element, count) = match stored.map(Ty::kind) {
            Some(TyKind::Array(element, count)) => (element, count.as_usize()),
            Some(TyKind::Slice(element)) => {
                let count = match &value {
                    Value::Ref(inner) | Value::InteriorRef(inner) => inner.array_len(),
                    _ => None,
                };
                (element, count)
            }
            _ => {
                return Err(error(
                    range,
                    "constant raw slices require a typed array allocation".into(),
                ));
            }
        };
        if stored_element != element {
            let source = Ty::raw_ptr(
                flux_ty::Mutability::Not,
                stored.ok_or_else(|| unsupported_view(range))?,
            );
            let view = Value::PointerOffset {
                pointer: Arc::new(value),
                source,
                offset: 0,
                target: pointer_ty,
                len: None,
            };
            return self.slice_from_pointer(view, pointer_ty, len, result_ty, range);
        }
        let Some(count) = count else {
            return Err(unsupported_view(range));
        };
        if len > count {
            return Err(error(range, "constant raw slice is out of bounds".into()));
        }
        // No reference is formed by raw-slice construction. Mutable references
        // still obey subslice_value's existing constant-memory restrictions.
        let source_ty = Ty::raw_ptr(
            flux_ty::Mutability::Not,
            stored.ok_or_else(|| unsupported_view(range))?,
        );
        let mut view = self.subslice_value(value, 0, len as usize, source_ty, mutable, range)?;
        if let Value::PointerOffset { target, .. } = &mut view {
            *target = result_ty;
        }
        Ok(view)
    }

    /// The initial value of static `id`, read at `range`. A constant may
    /// not read a `static mut`, whose value may change; a static's
    /// initializer reads its initial value.
    pub(super) fn static_value(
        &mut self,
        id: ConstId,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let id = self.runtime_linked_static(id);
        let in_static = self
            .in_progress
            .first()
            .is_some_and(|c| self.items.consts[c.konst].is_static.is_some());
        if !self.is_runtime()
            && !in_static
            && (self.items.consts[id].is_static_mut()
                || flux_solve::traits::has_interior_mutability(
                    self.items,
                    self.sigs,
                    self.sigs.consts[id],
                ))
        {
            return Err(error(
                range,
                "constant accesses mutable global memory".to_owned(),
            ));
        }
        if let Some(value) = self.static_memory.get(&id) {
            return Ok(value.clone());
        }
        let outermost = self.in_progress.len() == 1;
        let value = self.eval_const(id).map_err(|e| used(e, range, outermost))?;
        let value = self.byte_storage(value, self.sigs.consts[id], range)?;
        self.static_memory.insert(id, value.clone());
        Ok(value)
    }

    /// Why writing to a static at compile time fails, as rustc says.
    pub(super) fn static_write(&self) -> &'static str {
        let in_static = self
            .in_progress
            .first()
            .is_some_and(|c| self.items.consts[c.konst].is_static.is_some());
        if in_static {
            "modifying a static's initial value from another static's initializer"
        } else {
            "constant accesses mutable global memory"
        }
    }
}

pub(super) fn unsupported_view(range: TextRange) -> EvalError {
    error(
        range,
        "this pointer reinterpretation in constants is not supported yet".into(),
    )
}

pub(super) fn pointer_pointee(ty: Ty) -> Option<Ty> {
    match ty.kind() {
        TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee) => Some(pointee),
        _ => None,
    }
}

pub(super) fn pointer_view(value: Value, source: Ty, target: Ty) -> Value {
    if matches!(value, Value::RawAddr(_)) {
        return value;
    }
    let (pointer, source) = match value {
        Value::PointerView {
            pointer, source, ..
        } => (pointer, source),
        value => (Arc::new(value), source),
    };
    let stored = pointer_pointee(source);
    let viewed = pointer_pointee(target);
    // A str and its byte slice have the same initialized storage and length.
    // The reverse direction still needs UTF-8 validation when referenced.
    let bytes_of_str = matches!((stored.map(Ty::kind), viewed.map(Ty::kind)),
        (Some(TyKind::Str), Some(TyKind::Slice(elem))) if elem == Ty::int(IntTy::U8));
    if stored == viewed || bytes_of_str {
        (*pointer).clone()
    } else {
        Value::PointerView {
            pointer,
            source,
            target,
        }
    }
}

/// The value of the index in `local`, checked against the length before.
pub(super) fn index(
    locals: &[Option<Value>],
    local: crate::Local,
    range: TextRange,
) -> Result<usize, EvalError> {
    match &locals[local.index()] {
        Some(Value::Int { bits, .. }) => Ok(*bits as usize),
        Some(Value::Memory { bytes, .. }) => Ok(bytes.read_bits(0, 8, range)? as usize),
        _ => Err(error(range, "use of an uninitialized value".into())),
    }
}
