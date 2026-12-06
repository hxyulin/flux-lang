//! Live frame allocations and typed, bounded writes through constant pointers.
use super::*;

pub(super) struct FrameAllocation {
    pub ty: Ty,
    pub value: Value,
    pub align: Option<u64>,
}

// Retain the original allocation so pointer identity cannot be reused while
// the materialization cache still contains its key.
struct MaterializedFields {
    _original: Arc<[Value]>,
    result: Arc<[Value]>,
    changed: bool,
}
type MaterializationCache = FxHashMap<(usize, Ty, Option<u32>), MaterializedFields>;

struct Dereference<'a> {
    pointer: Value,
    source: Ty,
    remaining: &'a [ProjectionElem],
}

impl Evaluator<'_> {
    pub(super) fn frame_write_origin(
        pointer: &Value,
        offset: u64,
        size: u64,
    ) -> Option<LocalOrigin> {
        let Value::FramePointer {
            origin,
            writable: true,
            write_bounds,
            ..
        } = pointer
        else {
            return None;
        };
        (origin.mutable
            && write_bounds.is_none_or(|(start, end)| {
                start <= offset && offset.checked_add(size).is_some_and(|at| at <= end)
            }))
        .then_some(*origin)
    }

    pub(super) fn interior_cell(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _) if ["cell", "unsafe_cell"]
            .iter().any(|name| flux_solve::is_lang_struct(self.items, adt.strukt, name)))
    }

    pub(super) fn frame_allocation(
        &self,
        origin: LocalOrigin,
        range: TextRange,
    ) -> Result<&FrameAllocation, EvalError> {
        self.frame_memory.get(&origin.token).ok_or_else(|| {
            let message = if self.was_freed(origin.token) {
                "use after free"
            } else {
                "dangling reference to local constant storage"
            };
            error(range, message.into())
        })
    }
    pub(super) fn allocation_align(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        if let Value::FramePointer { origin, .. } = value
            && let Some(align) = self.frame_allocation(*origin, range)?.align
        {
            return Ok(align);
        }
        Ok(self.view_layout(ty, range)?.align)
    }

    pub(super) fn sync_frame(&self, locals: &mut [Option<Value>]) {
        if let Some(frame) = self.frame_slots.last() {
            for &(index, token) in frame {
                if let Some(allocation) = self.frame_memory.get(&token) {
                    locals[index] = Some(allocation.value.clone());
                }
            }
        }
    }
    /// Drop temporary snapshots before a callee mutates the canonical storage.
    pub(super) fn release_frame(&self, locals: &mut [Option<Value>]) {
        if let Some(frame) = self.frame_slots.last() {
            for &(index, _) in frame {
                locals[index] = None;
            }
        }
    }
    pub(super) fn frame_assign(
        &mut self,
        body: &Body,
        locals: &mut [Option<Value>],
        generics: GenericArgs,
        dest: &Place,
        value: Value,
        range: TextRange,
    ) -> Result<(), EvalError> {
        self.sync_frame(locals);
        if let Some(Dereference {
            pointer,
            source,
            remaining,
        }) = self.deref_base(body, locals, generics, dest, range)?
        {
            let ty = body.place_ty(dest, self.sigs).subst(generics);
            let alignment = if self.is_runtime() && !remaining.is_empty() {
                // A packed field may be unaligned even when the dereferenced pointer is aligned.
                let pointee = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
                let align = self.view_layout(pointee, range)?.align;
                let (_, _, offset) = self.pointer_origin(pointer.clone(), source, range)?;
                Some((align, offset))
            } else {
                None
            };
            let pointer = self.projected_address(
                pointer,
                source,
                remaining,
                locals,
                Ty::raw_ptr(flux_ty::Mutability::Mut, ty),
                range,
            )?;
            self.release_frame(locals);
            return self.frame_store_at(
                &pointer,
                Ty::raw_ptr(flux_ty::Mutability::Mut, ty),
                value,
                alignment,
                range,
            );
        }
        let origin = self
            .local_borrows
            .last()
            .and_then(|frame| frame.get(dest.local.index()))
            .copied()
            .flatten();
        if let Some(origin) = origin
            && let Some(allocation) = self.frame_memory.get(&origin.token)
            && matches!(allocation.value, Value::Memory { .. })
        {
            let ty = allocation.ty;
            let target = body.place_ty(dest, self.sigs).subst(generics);
            let offset = if dest.projection.is_empty() {
                0
            } else {
                let mutable = flux_ty::Mutability::Mut;
                let pointer_ty = Ty::raw_ptr(mutable, target);
                let pointer = self.projected_address(
                    Value::FramePointer {
                        origin,
                        ty,
                        writable: true,
                        write_bounds: None,
                    },
                    Ty::raw_ptr(mutable, ty),
                    &dest.projection,
                    locals,
                    pointer_ty,
                    range,
                )?;
                self.pointer_origin(pointer, pointer_ty, range)?.2
            };
            locals[dest.local.index()] = None;
            let mut allocation = self
                .frame_memory
                .remove(&origin.token)
                .expect("live local allocation");
            let result =
                self.overwrite_bytes(&mut allocation.value, ty, offset, &value, target, range);
            self.frame_memory.insert(origin.token, allocation);
            return result;
        }
        let token = origin
            .map(|origin| origin.token)
            .filter(|token| self.frame_memory.contains_key(token));
        if let Some(token) = token {
            locals[dest.local.index()] = None;
            locals[dest.local.index()] = Some(std::mem::replace(
                &mut self.frame_memory.get_mut(&token).unwrap().value,
                Value::unit(),
            ));
            let result = write(self, locals, dest, value, range);
            self.frame_memory.get_mut(&token).unwrap().value =
                locals[dest.local.index()].take().unwrap();
            result
        } else {
            write(self, locals, dest, value, range)
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn frame_address(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        place: &Place,
        raw: bool,
        mutable: flux_ty::Mutability,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let target_ty = body.place_ty(place, self.sigs).subst(generics);
        let shared_cell =
            !raw && mutable == flux_ty::Mutability::Not && self.interior_cell(target_ty);
        if mutable == flux_ty::Mutability::Mut {
            let empty = match target_ty.kind() {
                TyKind::Array(_, len) => len.as_usize() == Some(0),
                TyKind::Slice(_) => true,
                _ => false,
            };
            if empty
                && place.projection.as_ref() == [ProjectionElem::Deref]
                && locals
                    .get(place.local.index())
                    .and_then(Option::as_ref)
                    .is_some_and(|v| !Self::is_frame_pointer(v))
            {
                let value =
                    self.operand(body, locals, generics, &Operand::Copy(place.clone()), range)?;
                if matches!(&value,Value::Aggregate(fields) if fields.is_empty()) {
                    return Ok(Value::Ref(Arc::new(value)));
                }
            }
            if empty
                && place.projection.is_empty()
                && body.locals[place.local].kind.is_temp()
                && let Some(Some(value @ Value::Aggregate(fields))) =
                    locals.get(place.local.index())
                && fields.is_empty()
            {
                return Ok(Value::Ref(Arc::new(value.clone())));
            }
        }
        let target = if raw {
            Ty::raw_ptr(mutable, target_ty)
        } else {
            Ty::new(TyKind::Ref(mutable, target_ty))
        };
        let (pointer, source, projection) = if let Some(Dereference {
            pointer,
            source,
            remaining,
        }) =
            self.deref_base(body, locals, generics, place, range)?
        {
            (pointer, source, remaining)
        } else {
            let value = locals[place.local.index()]
                .as_ref()
                .ok_or_else(|| error(range, "use of an uninitialized value".into()))?
                .clone();
            let ty = body.locals[place.local].ty.subst(generics);
            if !self.is_runtime()
                && !shared_cell
                && mutable != flux_ty::Mutability::Mut
                && self.inline_interior(&value, ty)
            {
                return Err(error(
                    range,
                    "borrowing UnsafeCell in constants is not supported yet".into(),
                ));
            }
            let writable = matches!(
                body.locals[place.local].kind,
                crate::LocalKind::Param | crate::LocalKind::User { mutable: true, .. }
            ) || mutable == flux_ty::Mutability::Mut
                || shared_cell;
            let mut origin = self.local_origin(place.local, writable);
            // An earlier shared address can name the same allocation as a later drop borrow.
            origin.mutable |= self.is_runtime() && writable;
            if !self.frame_memory.contains_key(&origin.token) {
                let value = self.byte_storage(value, ty, range)?;
                self.frame_memory.insert(
                    origin.token,
                    FrameAllocation {
                        ty,
                        value,
                        align: None,
                    },
                );
                self.frame_slots
                    .last_mut()
                    .unwrap()
                    .push((place.local.index(), origin.token));
            }
            (
                Value::FramePointer {
                    origin,
                    ty,
                    writable: mutable == flux_ty::Mutability::Mut || shared_cell,
                    write_bounds: None,
                },
                Ty::raw_ptr(mutable, ty),
                &place.projection[..],
            )
        };
        if self.is_runtime()
            && projection.is_empty()
            && let Value::DynPointer {
                pointer,
                concrete,
                object,
                ..
            } = pointer
        {
            return Ok(Value::DynPointer {
                pointer,
                concrete,
                object,
                mutable,
            });
        }
        let mut pointer =
            self.projected_address(pointer, source, projection, locals, target, range)?;
        if mutable == flux_ty::Mutability::Not {
            // Flux's RefCell implementation stores its interior-mutable payload directly.
            let ref_cell_payload = self.is_runtime()
                && !raw
                && matches!((pointer_pointee(source).map(Ty::kind), projection),
                    (Some(TyKind::Adt(adt, _)), [ProjectionElem::Field(index)])
                    if flux_solve::is_lang_struct(self.items, adt.strukt, "ref_cell")
                        && self.items.structs[adt.strukt].fields[*index as usize].name.as_str() == "value");
            if self.is_runtime()
                && (shared_cell || ref_cell_payload)
                && !self.sigs.is_unsized(target_ty)
                && let Some(interior) = self.runtime_cell_cast(&pointer, target, target, range)?
            {
                pointer = interior;
            } else {
                let bounds = if shared_cell && let Value::PointerOffset { offset, .. } = pointer {
                    let layout = self.view_layout(target_ty, range)?;
                    layout.exact.then_some((offset, offset + layout.size))
                } else {
                    None
                };
                Self::restrict_frame_writes(&mut pointer, bounds);
            }
        }
        if !raw {
            let value = self.pointer_value(&pointer, target, target, range)?;
            self.initialized(&value, target_ty, range)?;
        }
        Ok(pointer)
    }

    pub(super) fn reborrows_frame(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        place: &Place,
        range: TextRange,
    ) -> bool {
        place
            .projection
            .iter()
            .skip(1)
            .any(|p| *p == ProjectionElem::Deref)
            && self
                .deref_base(body, locals, generics, place, range)
                .ok()
                .flatten()
                .is_some_and(|base| Self::is_frame_pointer(&base.pointer))
    }

    /// A dereference may follow fields or indices, such as a reference
    /// stored in an Option or returned in one field of a tuple.
    fn deref_base<'p>(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        place: &'p Place,
        range: TextRange,
    ) -> Result<Option<Dereference<'p>>, EvalError> {
        let Some(index) = place.projection.iter().rposition(|p| {
            *p == ProjectionElem::Deref || (self.is_runtime() && *p == ProjectionElem::BoxDeref)
        }) else {
            return Ok(None);
        };
        let base = Place {
            local: place.local,
            projection: place.projection[..index].into(),
        };
        let source = body.place_ty(&base, self.sigs).subst(generics);
        let pointer = self.operand(body, locals, generics, &Operand::Copy(base), range)?;
        let (pointer, source) = if self.is_runtime() {
            self.runtime_place_pointer(pointer, source, range)?
        } else {
            (pointer, source)
        };
        Ok(Some(Dereference {
            pointer,
            source,
            remaining: &place.projection[index + 1..],
        }))
    }
    pub(super) fn frame_slice_view(
        &mut self,
        value: &Value,
        from: Ty,
        to: Ty,
        range: TextRange,
    ) -> Result<Option<Value>, EvalError> {
        if Self::is_frame_pointer(value)
            && matches!(pointer_pointee(to).map(Ty::kind), Some(TyKind::Slice(_)))
            && let Some(len) = pointer_pointee(from).and_then(Ty::array_len)
        {
            let (pointer, source, offset) = self.pointer_origin(value.clone(), from, range)?;
            return Ok(Some(Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: to,
                len: Some(len),
            }));
        }
        Ok(None)
    }
    pub(super) fn is_frame_pointer(value: &Value) -> bool {
        match value {
            Value::FramePointer { .. } => true,
            Value::PointerView { pointer, .. } | Value::PointerOffset { pointer, .. } => {
                Self::is_frame_pointer(pointer)
            }
            _ => false,
        }
    }
    fn restrict_frame_writes(value: &mut Value, bounds: Option<(u64, u64)>) {
        match value {
            Value::FramePointer {
                writable,
                write_bounds,
                ..
            } => {
                if let Some((start, end)) = bounds {
                    *write_bounds = Some(
                        write_bounds.map_or((start, end), |(lo, hi)| (lo.max(start), hi.min(end))),
                    );
                } else {
                    *writable = false;
                }
            }
            Value::PointerView { pointer, .. } | Value::PointerOffset { pointer, .. } => {
                Self::restrict_frame_writes(Arc::make_mut(pointer), bounds);
            }
            _ => {}
        }
    }
    pub(super) fn frame_store(
        &mut self,
        pointer: &Value,
        pointer_ty: Ty,
        value: Value,
        range: TextRange,
    ) -> Result<(), EvalError> {
        self.frame_store_at(pointer, pointer_ty, value, None, range)
    }

    fn frame_store_at(
        &mut self,
        pointer: &Value,
        pointer_ty: Ty,
        value: Value,
        alignment: Option<(u64, u64)>,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let target = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        self.initialized(&value, target, range)?;
        let (base, _, offset) = self.pointer_origin(pointer.clone(), pointer_ty, range)?;
        let target_layout = self.view_layout(target, range)?;
        let (align, align_at) = alignment.unwrap_or((target_layout.align, offset));
        if self.is_runtime()
            && let Value::RawAddr(address) = base
        {
            if address.wrapping_add(align_at) == 0 {
                return Err(error(range, "null pointer write".into()));
            }
            if address.wrapping_add(align_at) % align != 0 {
                return Err(error(range, "misaligned write".into()));
            }
            if target_layout.size == 0 {
                return Ok(());
            }
            return Err(error(
                range,
                "writing through a pointer without provenance".into(),
            ));
        }
        if let Value::Static(id) = base
            && self.is_runtime()
        {
            let id = self.runtime_linked_static(id);
            let ty = self.sigs.consts[id];
            if !self.items.consts[id].is_static_mut()
                && !flux_solve::traits::has_interior_mutability(self.items, self.sigs, ty)
            {
                return Err(error(range, "writing to read-only memory".into()));
            }
            let mut storage = self.static_value(id, range)?;
            let layout = self.view_layout(ty, range)?;
            if offset
                .checked_add(target_layout.size)
                .is_none_or(|end| end > layout.size)
            {
                return Err(error(range, "out-of-bounds write".into()));
            }
            if layout.align < align || align_at % align != 0 {
                return Err(error(range, "misaligned write".into()));
            }
            self.overwrite_bytes(&mut storage, ty, offset, &value, target, range)?;
            self.static_memory.insert(id, storage);
            return Ok(());
        }
        let origin =
            Self::frame_write_origin(&base, offset, target_layout.size).ok_or_else(|| {
                error(
                    range,
                    "constant writes require mutable local storage".into(),
                )
            })?;
        let allocation = self.frame_allocation(origin, range)?;
        let ty = allocation.ty;
        let layout = self.view_layout(ty, range)?;
        if offset
            .checked_add(target_layout.size)
            .is_none_or(|end| end > layout.size)
        {
            return Err(error(
                range,
                "constant pointer write is out of bounds".into(),
            ));
        }
        if self.allocation_align(&base, ty, range)? < align || align_at % align != 0 {
            return Err(error(range, "unaligned constant pointer write".into()));
        }
        let mut allocation = self.frame_memory.remove(&origin.token).unwrap();
        let result = self.write_memory(&mut allocation.value, ty, offset, target, value, range, 0);
        self.frame_memory.insert(origin.token, allocation);
        result
    }
    pub(super) fn read_marker(
        &mut self,
        value: Value,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if let Value::Memory { ty, bytes } = &value
            && !matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt))
        {
            return self.decode_bytes(bytes, 0, *ty, range, 0);
        }
        if let Value::ByteFill { ty, byte } = value {
            return self.decode_byte_fill(ty, byte, range, 0);
        }
        if let Value::Uninit(ty) = value {
            if self.maybe_uninit(ty) {
                return Ok(value);
            }
            if self.view_layout(ty, range)?.size == 0 {
                return self.zero_sized(ty, range);
            }
            return Err(error(range, "use of an uninitialized value".into()));
        }
        Ok(value)
    }
    pub(super) fn maybe_uninit(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _) if flux_solve::is_lang_struct(self.items, adt.strukt, "maybe_uninit"))
    }
    pub(super) fn materialize_storage(
        &mut self,
        value: &mut Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        self.materialize_at(value, ty, range, &mut FxHashMap::default(), 0)
            .map(|_| ())
    }
    fn materialize_at(
        &mut self,
        value: &mut Value,
        ty: Ty,
        range: TextRange,
        memo: &mut MaterializationCache,
        depth: u32,
    ) -> Result<bool, EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        if self.maybe_uninit(ty) {
            return Ok(false);
        }
        if let Value::Memory { bytes, .. } = value
            && !matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt))
        {
            *value = self.decode_bytes(bytes, 0, ty, range, depth)?;
            return Ok(true);
        }
        if let Value::ByteFill { byte, .. } = *value
            && !self.keeps_byte_fill(ty, byte)
        {
            *value = self.decode_byte_fill(ty, byte, range, depth)?;
            return Ok(true);
        }
        if matches!(value, Value::Uninit(_)) {
            let layout = self.view_layout(ty, range)?;
            if layout.size == 0 && !layout.uninhabited {
                *value = self.zero_sized(ty, range)?;
                return Ok(true);
            }
            return Ok(false);
        }
        let (fields, variant) = match value {
            Value::Aggregate(fields) => (fields, None),
            Value::Variant { fields, index, .. } => (fields, Some(*index)),
            _ => return Ok(false),
        };
        let key = (Arc::as_ptr(fields) as *const Value as usize, ty, variant);
        if let Some(cached) = memo.get(&key) {
            *fields = cached.result.clone();
            return Ok(cached.changed);
        }
        let original = fields.clone();
        let types = if let Some(index) = variant {
            flux_solve::variant_fields(self.sigs, ty, index)
                .ok_or_else(|| unsupported_view(range))?
                .to_vec()
        } else if let TyKind::Array(element, _) = ty.kind() {
            vec![element; fields.len()]
        } else {
            flux_solve::fields(self.sigs, ty)
                .unwrap_or_default()
                .to_vec()
        };
        let mut result = None;
        for (index, field_ty) in types.into_iter().enumerate() {
            let mut field = fields[index].clone();
            if self.materialize_at(&mut field, field_ty, range, memo, depth + 1)? {
                result.get_or_insert_with(|| fields.to_vec())[index] = field;
            }
        }
        let changed = result.is_some();
        if let Some(result) = result {
            if let TyKind::Adt(adt, _) = ty.kind() {
                self.validate_lang_fields(adt.strukt, &result, range)?;
            }
            *fields = result.into();
        }
        memo.insert(
            key,
            MaterializedFields {
                _original: original,
                result: fields.clone(),
                changed,
            },
        );
        Ok(changed)
    }
    pub(super) fn initialized(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        self.initialized_at(value, ty, range, &mut FxHashSet::default(), 0)
    }
    fn initialized_at(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
        memo: &mut FxHashSet<(usize, Ty, u32)>,
        depth: u32,
    ) -> Result<(), EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        if self.maybe_uninit(ty) {
            return Ok(());
        }
        if let Value::Memory { ty: stored, bytes } = value {
            let ty = match (ty.kind(), stored.kind()) {
                (TyKind::Slice(expected), TyKind::Array(element, _)) if expected == element => {
                    *stored
                }
                _ => ty,
            };
            self.decode_bytes(bytes, 0, ty, range, depth)?;
            return Ok(());
        }
        if let Value::ByteFill { ty: stored, byte } = *value {
            if self.is_runtime()
                && matches!((ty.kind(), stored.kind()),
                    (TyKind::Slice(expected), TyKind::Array(element, _)) if expected == element)
                && self.view_layout(stored, range)?.size == 0
            {
                return Ok(());
            }
            self.decode_byte_fill(ty, byte, range, depth)?;
            return Ok(());
        }
        if let Value::Union { field, value } = value {
            let types = flux_solve::fields(self.sigs, ty).ok_or_else(|| unsupported_view(range))?;
            let ty = *types
                .get(*field as usize)
                .ok_or_else(|| unsupported_view(range))?;
            return self.initialized_at(value, ty, range, memo, depth + 1);
        }
        let (fields, types, variant) = match value {
            Value::Uninit(_) => return Err(error(range, "use of an uninitialized value".into())),
            Value::Aggregate(fields) => (
                fields,
                if let TyKind::Array(element, _) = ty.kind() {
                    vec![element; fields.len()]
                } else {
                    flux_solve::fields(self.sigs, ty)
                        .unwrap_or_default()
                        .to_vec()
                },
                u32::MAX,
            ),
            Value::Variant { fields, index, .. } => (
                fields,
                flux_solve::variant_fields(self.sigs, ty, *index)
                    .unwrap_or_default()
                    .to_vec(),
                *index,
            ),
            _ => return Ok(()),
        };
        let key = (Arc::as_ptr(fields) as *const Value as usize, ty, variant);
        if memo.contains(&key) {
            return Ok(());
        }
        for (value, ty) in fields.iter().zip(types) {
            self.initialized_at(value, ty, range, memo, depth + 1)?;
        }
        memo.insert(key);
        Ok(())
    }
    pub(super) fn expand_storage(&mut self, ty: Ty, range: TextRange) -> Result<Value, EvalError> {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        if matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt)) {
            return Err(error(range, "use of an uninitialized union".into()));
        }
        if self.view_layout(ty, range)?.uninhabited {
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        let types = if let TyKind::Array(element, length) = ty.kind() {
            let length = length.as_usize().ok_or_else(|| unsupported_view(range))?;
            self.charge_view(length, range)?;
            vec![element; length as usize]
        } else {
            flux_solve::fields(self.sigs, ty)
                .ok_or_else(|| error(range, "use of an uninitialized value".into()))?
                .to_vec()
        };
        self.charge_view(types.len() as u64, range)?;
        Ok(Value::Aggregate(
            types.into_iter().map(Value::Uninit).collect(),
        ))
    }
    pub(super) fn zero_sized(&mut self, ty: Ty, range: TextRange) -> Result<Value, EvalError> {
        let layout = self.view_layout(ty, range)?;
        if layout.uninhabited || layout.size != 0 {
            return Err(error(range, "use of an uninitialized value".into()));
        }
        if let TyKind::Adt(adt, _) = ty.kind()
            && let Some(variants) = flux_solve::variants(self.sigs, ty)
        {
            for (index, types) in variants.iter().enumerate() {
                let mut values = Vec::new();
                let mut inhabited = true;
                for &field in *types {
                    if self.view_layout(field, range)?.uninhabited {
                        inhabited = false;
                        break;
                    }
                    values.push(self.zero_sized(field, range)?);
                }
                if inhabited {
                    return Ok(Value::Variant {
                        strukt: adt.strukt,
                        index: index as u32,
                        fields: values.into(),
                    });
                }
            }
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        let value = self.expand_storage(ty, range)?;
        let Value::Aggregate(fields) = value else {
            unreachable!()
        };
        let fields = fields
            .iter()
            .map(|v| {
                let Value::Uninit(ty) = v else { unreachable!() };
                self.zero_sized(*ty, range)
            })
            .collect::<Result<Arc<[_]>, _>>()?;
        Ok(Value::Aggregate(fields))
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_memory(
        &mut self,
        stored: &mut Value,
        ty: Ty,
        offset: u64,
        target: Ty,
        value: Value,
        range: TextRange,
        depth: u32,
    ) -> Result<(), EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        if matches!(stored, Value::Memory { .. }) {
            return self.overwrite_bytes(stored, ty, offset, &value, target, range);
        }
        if offset == 0 && ty == target {
            *stored = value;
            return Ok(());
        }
        if let Value::UnionBytes(bytes) = stored
            && target == Ty::int(IntTy::U8)
            && let Value::Int {
                bits,
                ty: IntTy::U8,
            } = value
        {
            let byte = Arc::make_mut(bytes)
                .get_mut(offset as usize)
                .ok_or_else(|| unsupported_view(range))?;
            *byte = bits as u8;
            return Ok(());
        }
        if self.maybe_uninit(ty) {
            // The first field is the payload. A write through a pointer to
            // that payload keeps all other bytes in their prior state.
            let field_ty = flux_solve::fields(self.sigs, ty)
                .and_then(|fields| fields.first().copied())
                .ok_or_else(|| unsupported_view(range))?;
            let mut field = match stored {
                Value::Union { field: 0, value } => (**value).clone(),
                Value::ByteFill { byte, .. } => Value::ByteFill {
                    ty: field_ty,
                    byte: *byte,
                },
                Value::Uninit(_) | Value::Union { .. } => Value::Uninit(field_ty),
                Value::UnionBytes(_)
                    if offset == 0
                        && self.view_layout(target, range)?.size
                            == self.view_layout(field_ty, range)?.size =>
                {
                    Value::Uninit(field_ty)
                }
                Value::UnionBytes(_) => {
                    self.memory_value(stored, ty, 0, field_ty, range, depth + 1)?
                }
                _ => return Err(unsupported_view(range)),
            };
            self.write_memory(
                &mut field,
                field_ty,
                offset,
                target,
                value,
                range,
                depth + 1,
            )?;
            *stored = Value::Union {
                field: 0,
                value: Arc::new(field),
            };
            return Ok(());
        }
        if target == Ty::int(IntTy::U8)
            && let Value::ByteFill { byte, .. } = *stored
            && ty.as_int().is_some()
        {
            *stored = self.decode_byte_fill(ty, byte, range, depth)?;
        }
        if target == Ty::int(IntTy::U8)
            && let (
                Value::Int {
                    bits: stored_bits, ..
                },
                Value::Int { bits: byte, .. },
            ) = (&mut *stored, &value)
            && ty.as_int().is_some()
            && offset < self.view_layout(ty, range)?.size
        {
            let shift = offset * 8;
            *stored_bits = (*stored_bits & !(0xffu128 << shift)) | ((byte & 0xff) << shift);
            return Ok(());
        }
        if ty.scalar_int().is_some() || ty.as_float().is_some() || ty == Ty::BOOL {
            return self.overwrite_bytes(stored, ty, offset, &value, target, range);
        }
        if matches!(stored, Value::Uninit(_)) {
            *stored = self.expand_storage(ty, range)?;
        } else if let Value::ByteFill { byte, .. } = *stored {
            *stored = self.expand_byte_fill(ty, byte, range)?;
        }
        let (variant, fields) = match stored {
            Value::Aggregate(fields) => (0, fields),
            Value::Variant { index, fields, .. } => (*index, fields),
            _ => {
                return Err(error(
                    range,
                    "partial scalar writes in constants are not supported yet".into(),
                ));
            }
        };
        let target_size = self.view_layout(target, range)?.size;
        if let TyKind::Array(element, _) = ty.kind() {
            let stride = self.view_layout(element, range)?.size;
            let index = offset.checked_div(stride).unwrap_or(0);
            let within = offset.checked_rem(stride).unwrap_or(0);
            if within
                .checked_add(target_size)
                .is_none_or(|end| end > stride)
            {
                return Err(unsupported_view(range));
            }
            let field = Arc::make_mut(fields)
                .get_mut(index as usize)
                .ok_or_else(|| unsupported_view(range))?;
            return self.write_memory(field, element, within, target, value, range, depth + 1);
        }
        let index = self.memory_fields(ty, variant, range)?;
        let end = offset
            .checked_add(target_size)
            .ok_or_else(|| unsupported_view(range))?;
        let next = index.partition_point(|field| field.at <= offset);
        if let Some(field) = next.checked_sub(1).and_then(|i| index.get(i))
            && end <= field.end
        {
            return self.write_memory(
                &mut Arc::make_mut(fields)[field.index as usize],
                field.ty,
                offset - field.at,
                target,
                value,
                range,
                depth + 1,
            );
        }
        Err(error(
            range,
            "constant pointer write does not select a represented field".into(),
        ))
    }
}
