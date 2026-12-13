//! Raw copies and fills operate on storage before it is read as typed values.
use super::*;

impl Evaluator<'_> {
    pub(super) fn read_unaligned(
        &mut self,
        pointer: Value,
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let pointer_ty = Ty::raw_ptr(flux_ty::Mutability::Not, target);
        let (source, source_ty, offset) = self.pointer_origin(pointer, pointer_ty, range)?;
        if let Value::RawAddr(address) = source {
            if address != 0 && self.view_layout(target, range)?.size == 0 {
                return self.read_marker(Value::Uninit(target), range);
            }
            return Err(error(
                range,
                "constant unaligned read requires a valid pointer".into(),
            ));
        }
        let stored_ty = self.allocation_type(&source, source_ty, range)?;
        let stored = self.copy_source_storage(&source, source_ty, range)?;
        self.memory_value(&stored, stored_ty, offset, target, range, 0)
    }

    pub(super) fn copy_source_storage(
        &mut self,
        source: &Value,
        source_ty: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        match source {
            Value::FramePointer { origin, .. } => {
                Ok(self.frame_allocation(*origin, range)?.value.clone())
            }
            Value::Static(id) => self.static_value(*id, range),
            _ => self.pointer_value(source, source_ty, source_ty, range),
        }
    }

    pub(super) fn fill_storage(
        &mut self,
        destination: Value,
        element: Ty,
        count: u64,
        byte: u8,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let layout = self.view_layout(element, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        let bytes = count
            .checked_mul(layout.size)
            .filter(|&n| n <= i64::MAX as u64)
            .ok_or_else(|| error(range, "constant write_bytes size overflows isize".into()))?;
        let pointer = Ty::raw_ptr(flux_ty::Mutability::Mut, element);
        let (destination, pointer, offset) = self.pointer_origin(destination, pointer, range)?;
        if let Value::RawAddr(address) = destination
            && bytes == 0
            && address != 0
            && address % layout.align == 0
        {
            return Ok(());
        }
        let ty = self.allocation_type(&destination, pointer, range)?;
        let storage = self.view_layout(ty, range)?;
        if !storage.exact
            || self.allocation_align(&destination, ty, range)? < layout.align
            || offset % layout.align != 0
        {
            return Err(error(range, "unaligned constant write_bytes".into()));
        }
        if offset
            .checked_add(bytes)
            .is_none_or(|end| end > storage.size)
        {
            return Err(error(range, "constant write_bytes is out of bounds".into()));
        }
        if bytes == 0 {
            return Ok(());
        }
        let origin = Self::frame_write_origin(&destination, offset, bytes).ok_or_else(|| {
            error(
                range,
                "constant write_bytes requires mutable local storage".into(),
            )
        })?;
        if offset != 0 || bytes != storage.size {
            self.charge_view(count, range)?;
        }
        let version = self.bump_frame_epoch();
        let allocation = self
            .frame_memory
            .get_mut(&origin.token)
            .expect("validated allocation");
        Self::fill_bytes(&mut allocation.value, offset, bytes, byte);
        allocation.version = version;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn copy_storage(
        &mut self,
        source: Value,
        destination: Value,
        element: Ty,
        count: u64,
        operation: flux_hir::Intrinsic,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let element_layout = self.view_layout(element, range)?;
        if !element_layout.exact {
            return Err(error(
                range,
                "constant copy element layout is not supported yet".into(),
            ));
        }
        let bytes = count
            .checked_mul(element_layout.size)
            .filter(|&n| n <= i64::MAX as u64)
            .ok_or_else(|| error(range, "constant copy size overflows isize".into()))?;
        let source_ty = Ty::raw_ptr(flux_ty::Mutability::Not, element);
        let destination_ty = Ty::raw_ptr(flux_ty::Mutability::Mut, element);
        let (source, source_ty, source_offset) = self.pointer_origin(source, source_ty, range)?;
        let (destination, destination_ty, destination_offset) =
            self.pointer_origin(destination, destination_ty, range)?;
        // Even empty copies require non-null, aligned pointers. They do not
        // access storage, so aligned dangling addresses are otherwise allowed.
        for (pointer, pointer_ty, offset) in [
            (&source, source_ty, source_offset),
            (&destination, destination_ty, destination_offset),
        ] {
            if let Value::RawAddr(address) = pointer {
                if *address == 0 || address % element_layout.align != 0 {
                    return Err(error(
                        range,
                        "constant copy requires non-null aligned pointers".into(),
                    ));
                }
                if bytes != 0 {
                    return Err(error(range, "constant copy requires an allocation".into()));
                }
            } else {
                let ty = self.allocation_type(pointer, pointer_ty, range)?;
                let layout = self.view_layout(ty, range)?;
                if !layout.exact
                    || self.allocation_align(pointer, ty, range)? < element_layout.align
                    || offset % element_layout.align != 0
                {
                    return Err(error(range, "unaligned constant copy".into()));
                }
                if offset
                    .checked_add(bytes)
                    .is_none_or(|end| end > layout.size)
                {
                    return Err(error(range, "constant copy is out of bounds".into()));
                }
            }
        }
        if bytes == 0 {
            return Ok(());
        }
        let origin =
            Self::frame_write_origin(&destination, destination_offset, bytes).ok_or_else(|| {
                error(
                    range,
                    "constant copies require mutable local storage".into(),
                )
            })?;
        if operation == flux_hir::Intrinsic::CopyNonoverlapping
            && matches!(&source, Value::FramePointer { origin: other, .. } if other.token == origin.token)
            && source_offset < destination_offset + bytes
            && destination_offset < source_offset + bytes
        {
            return Err(error(
                range,
                "overlapping constant copy_nonoverlapping".into(),
            ));
        }
        let stored_ty = self.allocation_type(&source, source_ty, range)?;
        // Snapshot before the first write: copy permits overlap in either direction.
        let stored = self.copy_source_storage(&source, source_ty, range)?;
        let incoming = self.copy_bytes(&stored, stored_ty, source_offset, bytes, range)?;
        let Value::Memory { ty, .. } = &incoming else {
            unreachable!("raw copy is backed by bytes")
        };
        let mut allocation = self
            .frame_memory
            .remove(&origin.token)
            .expect("validated destination allocation");
        let result = self.overwrite_bytes(
            &mut allocation.value,
            allocation.ty,
            destination_offset,
            &incoming,
            *ty,
            range,
        );
        allocation.version = self.bump_frame_epoch();
        self.frame_memory.insert(origin.token, allocation);
        result
    }
}
