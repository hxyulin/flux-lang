//! Operand, rvalue, assertion, and panic message evaluation.

use super::*;

impl Evaluator<'_> {
    pub(super) fn location(&self, file: FileId, offset: u32) -> Value {
        let (file, offset) = self.items.source_offset(file, offset);
        let Some(source) = self.items.files.get(&file) else {
            return Value::caller_location("", 1, 1);
        };
        let text = source.text();
        let at = text.floor_char_boundary((offset as usize).min(text.len()));
        let prefix = &text[..at];
        let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
        let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        Value::caller_location(&source.path.to_string_lossy(), line, column)
    }

    pub(super) fn assert_message(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        msg: &AssertMessage,
        range: TextRange,
    ) -> Result<String, EvalError> {
        let mut show = |op: &Operand| -> Result<String, EvalError> {
            Ok(show(&self.operand(body, locals, generics, op, range)?))
        };
        Ok(match msg {
            AssertMessage::DivisionByZero(l) => format!("attempt to divide `{}` by zero", show(l)?),
            AssertMessage::RemainderByZero(l) => format!(
                "attempt to calculate the remainder of `{}` with a divisor of zero",
                show(l)?
            ),
            AssertMessage::DivisionOverflow(l, r) => {
                format!(
                    "attempt to compute `{} / {}`, which would overflow",
                    show(l)?,
                    show(r)?
                )
            }
            AssertMessage::RemainderOverflow(l, r) => {
                format!(
                    "attempt to compute `{} % {}`, which would overflow",
                    show(l)?,
                    show(r)?
                )
            }
            AssertMessage::BoundsCheck { len, index } => {
                let mut number = |op: &Operand| -> Result<u128, EvalError> {
                    match self.operand(body, locals, generics, op, range)? {
                        Value::Int { bits, .. } => Ok(bits),
                        _ => unreachable!("lengths and indices are integers"),
                    }
                };
                format!(
                    "index out of bounds: the length is {} but the index is {}",
                    number(len)?,
                    number(index)?
                )
            }
        })
    }

    /// The message of a call of one of `core`'s panics, if `func` is
    /// one whose message is known: `panic`'s, a `c"..."` or a `"..."`,
    /// or `panic_display`'s `&str` (`panic!("{}", s)`, `expect`). Out
    /// of line, as evaluation recurses through its caller.
    #[inline(never)]
    pub(super) fn panic_message(
        &mut self,
        func: FunctionId,
        args: &[Operand],
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Option<String>, EvalError> {
        if Some(func) == self.items.panic_fn {
            let message = match args.first() {
                Some(Operand::Const(Constant::CStr(index))) => {
                    String::from_utf8_lossy(&body.c_strings[*index as usize]).into_owned()
                }
                Some(Operand::Const(Constant::Promoted { index, ty }))
                    if *ty == Ty::new(flux_ty::TyKind::Ref(flux_ty::Mutability::Not, Ty::STR)) =>
                {
                    let bytes: Vec<u8> = match body.promoted.get(*index as usize) {
                        Some(Value::Aggregate(bytes)) => bytes
                            .iter()
                            .map(|b| match b {
                                Value::Int { bits, .. } => *bits as u8,
                                _ => b'?',
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => "explicit panic".to_owned(),
            };
            return Ok(Some(message));
        }
        if self.items.functions[func].do_not_const_check
            && self
                .items
                .lang_fns
                .get(&flux_intern::Symbol::intern("panic_float_clamp"))
                == Some(&func)
        {
            return Ok(Some("min > max, or either was NaN".to_owned()));
        }
        let display = self
            .items
            .lang_fns
            .get(&flux_intern::Symbol::intern("panic_display"));
        if display == Some(&func)
            && let Some(arg) = args.first()
        {
            let value = self.operand(body, locals, generics, arg, range)?;
            return self.panic_string(value, range);
        }
        Ok(None)
    }

    /// Reads the validated elements of a named shared slice pattern.
    pub(crate) fn slice_pattern_elements(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<Option<Arc<[Value]>>, EvalError> {
        let viewed = match value {
            Value::PointerView {
                pointer,
                source,
                target,
            } => self.pointer_value(pointer, *source, *target, range)?,
            _ => self.pointer_value(value, ty, ty, range)?,
        };
        match viewed {
            Value::Aggregate(fields) => Ok(Some(fields)),
            _ => Ok(None),
        }
    }

    /// Validate the actual bytes behind an evaluated shared string pattern.
    /// Pointer views retain their allocation, offset and length checks.
    pub(crate) fn is_string_pattern(
        &mut self,
        value: &Value,
        range: TextRange,
    ) -> Result<bool, EvalError> {
        let ty = Ty::new(TyKind::Ref(flux_ty::Mutability::Not, Ty::STR));
        let bytes = match value {
            Value::PointerView {
                pointer,
                source,
                target,
            } => self.pointer_value(pointer, *source, *target, range)?,
            _ => self.pointer_value(value, ty, ty, range)?,
        };
        Ok(str_value(&Value::Ref(Arc::new(bytes))).is_some())
    }

    /// Formatting a panic reads live transient references just as ordinary
    /// evaluation does. These wrappers cannot be stripped without checking
    /// their frame tokens first.
    pub(super) fn panic_string(
        &mut self,
        mut value: Value,
        range: TextRange,
    ) -> Result<Option<String>, EvalError> {
        for _ in 0..=DEPTH_LIMIT {
            value = match value {
                Value::PointerOffset { target, .. } => {
                    self.pointer_value(&value, target, target, range)?
                }
                Value::FramePointer { ty, .. } => {
                    let pointer = Ty::raw_ptr(flux_ty::Mutability::Not, ty);
                    self.pointer_value(&value, pointer, pointer, range)?
                }
                Value::PointerView {
                    pointer,
                    source,
                    target,
                } => self.pointer_value(&pointer, source, target, range)?,
                Value::Ref(inner) => (*inner).clone(),
                Value::Aggregate(_) => return Ok(str_value(&Value::Ref(Arc::new(value)))),
                _ => return Ok(None),
            };
        }
        Err(unsupported_view(range))
    }

    pub(super) fn operand(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        operand: &Operand,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => {
                // Through a static's address: its initial value.
                if let Some(Some(Value::Static(id))) = locals.get(place.local.index())
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                {
                    let value = self.static_value(*id, range)?;
                    return self.projected_value(
                        locals,
                        &value,
                        &place.projection[1..],
                        self.sigs.consts[*id],
                        &[],
                        range,
                    );
                }
                if let Some(Some(Value::StaticPart { id, path })) = locals.get(place.local.index())
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                {
                    let (value, ty) = self.static_value_at(*id, path, range)?;
                    return self.projected_value(
                        locals,
                        &value,
                        &place.projection[1..],
                        ty,
                        &[],
                        range,
                    );
                }
                let value = locals[place.local.index()]
                    .as_ref()
                    .ok_or_else(|| error(range, "use of an uninitialized value".into()))?;
                self.projected_value(
                    locals,
                    value,
                    &place.projection,
                    body.locals[place.local].ty,
                    generics,
                    range,
                )
            }
            Operand::Const(constant) => match *constant {
                Constant::Static { id, .. } => Ok(Value::Static(self.runtime_linked_static(id))),
                Constant::ItemRef { id, args, .. } => {
                    let instance = flux_ty::ConstInstance {
                        konst: id,
                        args: Ty::list(&subst_list(args, generics)),
                    };
                    self.eval_instance(instance)
                        .map(|value| Value::Ref(Arc::new(value)))
                }
                Constant::Inline { index, .. } => {
                    let constant = self
                        .inline_constants
                        .last()
                        .and_then(|entries| entries.get(index as usize))
                        .ok_or_else(|| error(range, "inline constant is missing".into()))?;
                    self.inline_value(constant, generics, range)
                }
                Constant::Promoted { index, .. } => {
                    let value = self
                        .promoted
                        .last()
                        .and_then(|p| p.get(index as usize))
                        .cloned()
                        .ok_or_else(|| error(range, "a promoted constant is missing".to_owned()))?;
                    let value = if generics.is_empty() {
                        value
                    } else {
                        value.map_functions(&|instance| {
                            flux_solve::traits::resolve_instance(
                                self.items,
                                self.sigs,
                                flux_ty::Instance {
                                    function: instance.function,
                                    args: Ty::list(&subst_list(instance.args, generics)),
                                },
                            )
                        })
                    };
                    self.promoted_layouts(&value, range)?;
                    Ok(Value::Ref(Arc::new(value)))
                }
                Constant::Fn { function, args, .. } => {
                    Ok(Value::Function(flux_solve::traits::resolve_instance(
                        self.items,
                        self.sigs,
                        flux_ty::Instance {
                            function,
                            args: Ty::list(&subst_list(args, generics)),
                        },
                    )))
                }
                Constant::Float { bits, ty } => Ok(Value::Float { bits, ty }),
                Constant::Int { bits, ty } => Ok(Value::Int { bits, ty }),
                Constant::Bool(b) => Ok(Value::Bool(b)),
                Constant::Char(c) => Ok(Value::Int {
                    bits: u128::from(c),
                    ty: IntTy::U32,
                }),
                Constant::Unit | Constant::FnItem(_) => Ok(Value::unit()),
                Constant::CStr(index) => {
                    let bytes = body.c_strings[index as usize]
                        .iter()
                        .copied()
                        .chain(std::iter::once(0))
                        .map(|byte| Value::Int {
                            bits: u128::from(byte),
                            ty: IntTy::U8,
                        })
                        .collect();
                    Ok(Value::Ref(Arc::new(Value::Aggregate(bytes))))
                }
                Constant::TyConst { value, ty } => {
                    match Constant::of_ty_const(value.subst(generics), ty) {
                        Constant::TyConst { .. } => Err(error(
                            range,
                            "constant depends on a generic parameter".to_owned(),
                        )),
                        known => {
                            self.operand(body, locals, generics, &Operand::Const(known), range)
                        }
                    }
                }
                Constant::Item { id, args, .. } => {
                    let c = ConstInstance {
                        konst: id,
                        args: Ty::list(&subst_list(args, generics)),
                    };
                    let outermost = self.in_progress.len() == 1;
                    self.eval_instance(c).map_err(|e| used(e, range, outermost))
                }
            },
        }
    }

    /// Promotion bypasses aggregate evaluation. Constructing an enum
    /// still needs all its discriminants, including when nested in an
    /// array, so preserve layout errors and discriminant cycle checks.
    pub(super) fn promoted_layouts(
        &mut self,
        value: &Value,
        range: TextRange,
    ) -> Result<(), EvalError> {
        match value {
            Value::Variant { strukt, fields, .. } => {
                self.layout(*strukt, range)?;
                for field in fields.iter() {
                    self.promoted_layouts(field, range)?;
                }
            }
            Value::Memory { bytes, .. } => {
                for (_, _, value) in bytes.pointers() {
                    self.promoted_layouts(value, range)?;
                }
            }
            Value::Aggregate(fields) => {
                for field in fields.iter() {
                    self.promoted_layouts(field, range)?;
                }
            }
            Value::Ref(value) | Value::Union { value, .. } | Value::InteriorRef(value) => {
                self.promoted_layouts(value, range)?
            }
            Value::PointerView { pointer, .. }
            | Value::PointerOffset { pointer, .. }
            | Value::DynPointer { pointer, .. } => self.promoted_layouts(pointer, range)?,
            Value::Uninit(_)
            | Value::ByteFill { .. }
            | Value::UnionBytes(_)
            | Value::Float { .. }
            | Value::Int { .. }
            | Value::Bool(_)
            | Value::Static(_)
            | Value::StaticPart { .. }
            | Value::RawAddr(_)
            | Value::FramePointer { .. }
            | Value::Function(_) => {}
        }
        Ok(())
    }

    pub(super) fn rvalue(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        rvalue: &Rvalue,
        range: TextRange,
        wrapping: bool,
    ) -> Result<Value, EvalError> {
        // Constant dependencies usually pass through a plain operand. Keep
        // that recursive path out of the stack-heavy computation frame.
        if let Rvalue::Use(op) = rvalue {
            self.operand(body, locals, generics, op, range)
        } else {
            self.computed_rvalue(body, locals, generics, rvalue, range, wrapping)
        }
    }

    #[inline(never)]
    pub(super) fn computed_rvalue(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        rvalue: &Rvalue,
        range: TextRange,
        wrapping: bool,
    ) -> Result<Value, EvalError> {
        match rvalue {
            Rvalue::WithAddr(ptr, address) if self.is_runtime() => {
                let ty = body.operand_ty(ptr, self.sigs).subst(generics);
                let ptr = self.operand(body, locals, generics, ptr, range)?;
                let Value::Int { bits, .. } =
                    self.operand(body, locals, generics, address, range)?
                else {
                    return Err(error(
                        range,
                        "pointer mapping needs an integer address".into(),
                    ));
                };
                let original = self.runtime_address(ptr.clone(), ty, false, range)?;
                self.pointer_byte_offset(
                    ptr,
                    ty,
                    i128::from(bits as u64) - i128::from(original),
                    true,
                    range,
                )
            }
            Rvalue::WithAddr(..) => Err(error(
                range,
                "pointer address mapping is not supported in constants".into(),
            )),
            Rvalue::OffsetOf(ty, fields) => {
                let mut ty = ty.subst(generics);
                let mut offset = 0u64;
                for &field in fields {
                    ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
                    let layout = self.layout_of(ty, range)?;
                    if !layout.exact {
                        return Err(error(range, "field offset requires a known layout".into()));
                    }
                    let next = flux_solve::fields(self.sigs, ty)
                        .and_then(|f| f.get(field as usize))
                        .copied()
                        .ok_or_else(|| error(range, "invalid field offset path".into()))?;
                    offset += layout.field_offset(0, field);
                    ty = next;
                }
                Ok(Value::Int {
                    bits: offset as u128,
                    ty: IntTy::Usize,
                })
            }
            Rvalue::InlineAsm { .. } => Err(error(
                range,
                "inline assembly is not allowed in constants".into(),
            )),
            Rvalue::Use(_) => unreachable!("plain operands bypass this frame"),
            Rvalue::Aggregate(kind, ops) => {
                if let AggregateKind::Union(_, field) = *kind {
                    let value = self.operand(body, locals, generics, &ops[0], range)?;
                    return Ok(Value::Union {
                        field,
                        value: Arc::new(value),
                    });
                }
                if let AggregateKind::Variant(strukt, _) = *kind {
                    self.layout(strukt, range)?;
                }
                let fields = if ops.is_empty() {
                    Value::empty_fields()
                } else {
                    ops.iter()
                        .map(|op| self.operand(body, locals, generics, op, range))
                        .collect::<Result<Arc<[_]>, _>>()?
                };
                if let AggregateKind::Struct(strukt) = *kind {
                    self.validate_lang_fields(strukt, &fields, range)?;
                }
                Ok(match *kind {
                    AggregateKind::Variant(strukt, index) => Value::Variant {
                        strukt,
                        index,
                        fields,
                    },
                    AggregateKind::Union(..) => unreachable!("handled before collecting fields"),
                    AggregateKind::Tuple
                    | AggregateKind::Struct(_)
                    | AggregateKind::Array(_)
                    | AggregateKind::Closure => Value::Aggregate(fields),
                })
            }
            Rvalue::Repeat(op, count) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let element = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(op, self.sigs).subst(generics),
                );
                let count = count.subst(generics).as_usize().unwrap_or(0);
                let ty = Ty::array(element, count);
                if count >= MIN_FILL
                    && matches!(value, Value::Uninit(_))
                    && self.maybe_uninit(element)
                {
                    return self.byte_storage(Value::Uninit(ty), ty, range);
                }
                value.repeated(ty).ok_or_else(|| {
                    error(
                        range,
                        "arrays this large in constants are not supported yet".to_owned(),
                    )
                })
            }
            // An array's length is its type's; a slice is behind a
            // reference.
            Rvalue::Len { place, .. } => {
                let ty = body.place_ty(place, self.sigs).subst(generics);
                // Slice metadata is known from the stored array path. Reading
                // its length must not read an interior-mutable allocation.
                let stored = if place.projection.as_ref() == [ProjectionElem::Deref] {
                    let mut pointer = locals.get(place.local.index()).and_then(Option::as_ref);
                    while let Some(Value::PointerView { pointer: inner, .. }) = pointer {
                        pointer = Some(inner.as_ref());
                    }
                    if let Some(Value::PointerOffset { len: Some(len), .. }) = pointer {
                        return Ok(Value::Int {
                            bits: u128::from(*len),
                            ty: IntTy::Usize,
                        });
                    }
                    match pointer {
                        Some(pointer @ Value::FramePointer { .. }) => {
                            // A slice's length belongs to its pointer metadata,
                            // not to the mutable elements. The allocation shape
                            // is fixed for this borrow; checking its frame token
                            // does not require reading its copied contents.
                            Some(self.allocation_type(
                                pointer,
                                body.locals[place.local].ty.subst(generics),
                                range,
                            )?)
                        }
                        Some(Value::Static(id)) => Some(self.sigs.consts[*id]),
                        Some(Value::StaticPart { id, path }) => {
                            static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(len) = ty.array_len().or_else(|| stored.and_then(Ty::array_len)) {
                    Ok(Value::Int {
                        bits: u128::from(len),
                        ty: IntTy::Usize,
                    })
                } else {
                    match self.operand(
                        body,
                        locals,
                        generics,
                        &Operand::Copy(place.clone()),
                        range,
                    )? {
                        value if let Some(len) = value.array_len() => Ok(Value::Int {
                            bits: u128::from(len),
                            ty: IntTy::Usize,
                        }),
                        _ => Err(error(
                            range,
                            "references in constants are not supported yet".into(),
                        )),
                    }
                }
            }
            Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place) => {
                match self.operand(body, locals, generics, &Operand::Copy(place.clone()), range)? {
                    Value::Variant { strukt, index, .. } => {
                        let bits = self
                            .discriminant(strukt, index)
                            .map_err(|e| used(e, range, false))?;
                        Ok(Value::Int {
                            bits,
                            ty: flux_ty::discriminant_ty(self.items, strukt),
                        })
                    }
                    _ => unreachable!("discriminants are of enums"),
                }
            }
            // A raw pointer cast from a shared borrow of a mutable local
            // still uses the local's allocation after the borrow ends.
            Rvalue::Ref {
                raw,
                mutability,
                place,
                ..
            } if (self.is_runtime()
                && (place.projection.contains(&ProjectionElem::BoxDeref)
                    || place
                        .projection
                        .iter()
                        .filter(|elem| **elem == ProjectionElem::Deref)
                        .take(2)
                        .count()
                        == 2)
                || *mutability == flux_ty::Mutability::Mut
                || !place.projection.contains(&ProjectionElem::Deref)
                    && matches!(
                        body.locals[place.local].kind,
                        crate::LocalKind::User { .. } | crate::LocalKind::Param
                    )
                || *raw
                    && matches!(
                        body.locals[place.local].kind,
                        crate::LocalKind::User { .. } | crate::LocalKind::Param
                    )
                || !*raw
                    && place.projection.is_empty()
                    && matches!(body.locals[place.local].kind, crate::LocalKind::User { .. })
                    && self.interior_cell(body.locals[place.local].ty.subst(generics))
                || self.reborrows_frame(body, locals, generics, place, range)
                || locals
                    .get(place.local.index())
                    .and_then(Option::as_ref)
                    .is_some_and(|value| {
                        Self::is_frame_pointer(value) || matches!(value, Value::Memory { .. })
                    })
                || self
                    .local_borrows
                    .last()
                    .and_then(|f| f.get(place.local.index()))
                    .copied()
                    .flatten()
                    .is_some_and(|o| self.frame_memory.contains_key(&o.token)))
                && (self.is_runtime()
                    || !matches!(
                        locals.get(place.local.index()),
                        Some(Some(Value::Static(_) | Value::StaticPart { .. }))
                    )) =>
            {
                self.frame_address(body, locals, generics, place, *raw, *mutability, range)
            }
            Rvalue::Ref {
                raw,
                mutability,
                place,
                ..
            } if *raw || *mutability == flux_ty::Mutability::Not => {
                if (self.is_runtime() || place.projection.first() == Some(&ProjectionElem::Deref))
                    && let Some(deref) = place
                        .projection
                        .iter()
                        .rposition(|p| *p == ProjectionElem::Deref)
                {
                    let projection = &place.projection[deref + 1..];
                    let nested = if deref != 0 {
                        // A reference stored in a static/aggregate carries the
                        // referent's own allocation, independently of its container.
                        let mut pointer_place = place.clone();
                        pointer_place.projection = place.projection[..deref].to_vec().into();
                        let source = body.place_ty(&pointer_place, self.sigs).subst(generics);
                        let pointer = self.operand(
                            body,
                            locals,
                            generics,
                            &Operand::Copy(pointer_place),
                            range,
                        )?;
                        if projection.is_empty() {
                            if !*raw {
                                match &pointer {
                                    Value::PointerView {
                                        pointer,
                                        source,
                                        target,
                                    } => {
                                        self.validate_reference(pointer, *source, *target, range)?;
                                    }
                                    _ => {
                                        self.validate_reference(&pointer, source, source, range)?;
                                    }
                                }
                            }
                            return Ok(pointer);
                        }
                        Some((pointer, source))
                    } else {
                        None
                    };
                    let (pointer, source) = match &nested {
                        Some((pointer, source)) => (Some(pointer), *source),
                        None => (
                            locals.get(place.local.index()).and_then(Option::as_ref),
                            body.locals[place.local].ty.subst(generics),
                        ),
                    };
                    if !projection.is_empty()
                        && let Some(
                            value @ (Value::Ref(_)
                            | Value::InteriorRef(_)
                            | Value::FramePointer { .. }
                            | Value::PointerView { .. }
                            | Value::PointerOffset { .. }),
                        ) = pointer
                    {
                        let pointee = body.place_ty(place, self.sigs).subst(generics);
                        let target = if *raw {
                            Ty::raw_ptr(*mutability, pointee)
                        } else {
                            Ty::new(TyKind::Ref(*mutability, pointee))
                        };
                        let value = self.projected_address(
                            value.clone(),
                            source,
                            projection,
                            locals,
                            target,
                            range,
                        )?;
                        if !*raw {
                            self.validate_reference(&value, target, target, range)?;
                        }
                        return Ok(value);
                    }
                    if projection.is_empty()
                        && let Some(Value::DynPointer {
                            pointer,
                            concrete,
                            object,
                            ..
                        }) = pointer
                    {
                        return Ok(Value::DynPointer {
                            pointer: pointer.clone(),
                            concrete: *concrete,
                            object: *object,
                            mutable: *mutability,
                        });
                    }
                    if projection.is_empty()
                        && let Some(
                            value @ (Value::PointerView { .. } | Value::PointerOffset { .. }),
                        ) = pointer
                    {
                        if !*raw
                            && let Value::PointerView {
                                pointer,
                                source,
                                target,
                            } = value
                        {
                            self.validate_reference(pointer, *source, *target, range)?;
                        }
                        if !*raw && let Value::PointerOffset { target, .. } = value {
                            self.validate_reference(value, *target, *target, range)?;
                        }
                        let pointee = body.place_ty(place, self.sigs).subst(generics);
                        return Ok(pointer_view(
                            value.clone(),
                            source,
                            if *raw {
                                Ty::raw_ptr(*mutability, pointee)
                            } else {
                                Ty::new(TyKind::Ref(flux_ty::Mutability::Not, pointee))
                            },
                        ));
                    }
                    let origin = match pointer {
                        Some(Value::Static(id)) => Some((*id, Vec::new())),
                        Some(Value::StaticPart { id, path }) => Some((*id, path.to_vec())),
                        _ => None,
                    };
                    if let Some((id, mut path)) = origin {
                        let view = self.projection_type(source, &[ProjectionElem::Deref]);
                        let stored =
                            static_path_type(self.items, self.sigs, self.sigs.consts[id], &path)
                                .map(|ty| {
                                    flux_solve::traits::normalize(self.items, self.sigs, &[], ty)
                                });
                        let compatible = stored == Some(view)
                            || matches!((stored.map(Ty::kind), view.kind()),
                                (Some(TyKind::Array(a, _)), TyKind::Slice(b)) if a == b);
                        if !compatible {
                            return Err(error(range, "reborrowing reinterpreted static pointers in constants is not supported yet".into()));
                        }
                        for p in projection {
                            path.push(match *p {
                                ProjectionElem::Field(i) => StaticProjection::Field(i),
                                ProjectionElem::Downcast(i) => StaticProjection::Downcast(i),
                                ProjectionElem::Index(local) => {
                                    StaticProjection::Index(index(locals, local, range)? as u64)
                                }
                                ProjectionElem::ConstantIndex {
                                    offset, from_end, ..
                                } => {
                                    let stored = static_path_type(
                                        self.items,
                                        self.sigs,
                                        self.sigs.consts[id],
                                        &path,
                                    );
                                    let Some(TyKind::Array(_, len)) = stored.map(Ty::kind) else {
                                        return Err(error(
                                            range,
                                            "static slice projections are not supported yet".into(),
                                        ));
                                    };
                                    let len = len.as_usize().ok_or_else(|| {
                                        error(range, "unknown static array length".into())
                                    })?;
                                    StaticProjection::Index(if from_end {
                                        len - u64::from(offset)
                                    } else {
                                        u64::from(offset)
                                    })
                                }
                                ProjectionElem::Subslice { from, to, from_end } => {
                                    let len = static_path_type(
                                        self.items,
                                        self.sigs,
                                        self.sigs.consts[id],
                                        &path,
                                    )
                                    .and_then(Ty::array_len)
                                    .ok_or_else(|| {
                                        error(range, "unknown static array length".into())
                                    })?;
                                    let end = if from_end {
                                        len.checked_sub(u64::from(to))
                                    } else {
                                        Some(u64::from(to))
                                    };
                                    let len = end
                                        .filter(|&end| end <= len)
                                        .and_then(|end| end.checked_sub(u64::from(from)))
                                        .ok_or_else(|| {
                                            error(range, "static subslice is out of bounds".into())
                                        })?;
                                    StaticProjection::Subslice {
                                        from: u64::from(from),
                                        len,
                                    }
                                }
                                _ => {
                                    return Err(error(
                                        range,
                                        "nested static address projections are not supported yet"
                                            .into(),
                                    ));
                                }
                            });
                        }
                        if !*raw {
                            let target = body.place_ty(place, self.sigs).subst(generics);
                            self.check_static_address(id, &path, target, range)?;
                        }
                        return Ok(if path.is_empty() {
                            Value::Static(id)
                        } else {
                            Value::StaticPart {
                                id,
                                path: path.into(),
                            }
                        });
                    }
                }
                let mut origin = BorrowOrigin::default();
                let value = {
                    let root = locals[place.local.index()]
                        .as_ref()
                        .ok_or_else(|| error(range, "use of an uninitialized value".into()))?;
                    let mut reader = |value: &Value, read, range| match read {
                        ProjectionRead::Pointer(..) if let Value::ByteFill { ty, byte } = value => {
                            self.expand_byte_fill(*ty, *byte, range)
                        }
                        ProjectionRead::Pointer(source, target)
                            if matches!(value, Value::Static(_) | Value::StaticPart { .. }) =>
                        {
                            self.pointer_value(value, source, target, range)
                        }
                        ProjectionRead::UnionField { field, remaining } => {
                            let prefix = &place.projection[..place.projection.len() - remaining];
                            let ty = self.projection_type(
                                body.locals[place.local].ty.subst(generics),
                                prefix,
                            );
                            self.read_union_field(value, ty, field, range)
                        }
                        _ => Err(unsupported_view(range)),
                    };
                    project_with_reader(
                        locals,
                        root,
                        &place.projection,
                        range,
                        &mut origin,
                        &mut reader,
                    )?
                };
                let ty = body.place_ty(place, self.sigs).subst(generics);
                // Keep temporary UnsafeCell borrows within the supported constant rules.
                if !self.is_runtime() && self.inline_lang(&value, ty, &["unsafe_cell"]) {
                    return Err(error(
                        range,
                        "borrowing UnsafeCell in constants is not supported yet".into(),
                    ));
                }
                if !place.projection.contains(&ProjectionElem::Deref)
                    && body.locals[place.local].kind.is_temp()
                {
                    let flags = self.temporary_flags(body)[place.local.index()];
                    let promoted = flags & 2 != 0
                        || (flags & 1 != 0
                            && !self.inline_interior(&value, ty)
                            && !flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty));
                    if !promoted {
                        return self.frame_address(
                            body,
                            locals,
                            generics,
                            place,
                            *raw,
                            *mutability,
                            range,
                        );
                    }
                }
                Ok(if origin.interior || self.inline_interior(&value, ty) {
                    Value::InteriorRef(Arc::new(value))
                } else {
                    Value::Ref(Arc::new(value))
                })
            }
            // Reborrowing a promoted empty array or slice cannot mutate a
            // stored value. Keep the mutable-reference restriction for every
            // other pointee and for borrows of local array storage.
            Rvalue::Ref { place, .. }
                if place.projection.len() == 1
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                    && match body.place_ty(place, self.sigs).subst(generics).kind() {
                        TyKind::Array(_, len) => len.as_usize() == Some(0),
                        TyKind::Slice(_) => true,
                        _ => false,
                    } =>
            {
                let value =
                    self.operand(body, locals, generics, &Operand::Copy(place.clone()), range)?;
                match value {
                    Value::Aggregate(ref fields) if fields.is_empty() => {
                        Ok(Value::Ref(Arc::new(value)))
                    }
                    _ => Err(error(
                        range,
                        "mutable references in constants are not supported yet".to_owned(),
                    )),
                }
            }
            // A reference to an array as one to a slice holds the same
            // elements.
            Rvalue::Unsize(op, to) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let to =
                    flux_solve::traits::normalize(self.items, self.sigs, &[], to.subst(generics));
                let from = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(op, self.sigs).subst(generics),
                );
                if self.is_runtime()
                    && (flux_ty::nonnull_pointee(self.items, to).is_some()
                        || pointer_pointee(to).is_some_and(|ty| {
                            matches!(ty.kind(), TyKind::Adt(..))
                                && self.sigs.metadata(ty) == flux_ty::Metadata::Length
                                && pointer_pointee(from).is_some_and(|source| {
                                    self.sigs.structural_tail(source).array_len().is_some()
                                })
                        })
                        || flux_solve::box_pointee(to).is_some_and(|ty| {
                            matches!(
                                self.sigs.metadata(ty),
                                flux_ty::Metadata::VTable | flux_ty::Metadata::Length
                            )
                        }))
                {
                    return self.runtime_unsize_owned(value, from, to, range);
                }
                if flux_ty::nonnull_pointee(self.items, to).is_some() {
                    return Err(error(
                        range,
                        "NonNull unsizing in constants is not supported yet".into(),
                    ));
                }
                if flux_solve::box_pointee(to)
                    .is_some_and(|ty| self.sigs.metadata(ty) == flux_ty::Metadata::VTable)
                {
                    return Err(error(
                        range,
                        "boxed trait object constant evaluation is not supported yet".into(),
                    ));
                }
                if let Some(view) = self.frame_slice_view(&value, from, to, range)? {
                    return Ok(view);
                }
                if let Some(object) = pointer_pointee(to)
                    .filter(|&ty| self.sigs.metadata(ty) == flux_ty::Metadata::VTable)
                {
                    let mutable = match to.kind() {
                        TyKind::Ref(m, _) | TyKind::RawPtr(m, _) => m,
                        _ => unreachable!(),
                    };
                    return match value {
                        Value::DynPointer {
                            pointer, concrete, ..
                        } => Ok(Value::DynPointer {
                            pointer,
                            concrete,
                            object,
                            mutable,
                        }),
                        Value::Ref(_)
                        | Value::Static(_)
                        | Value::StaticPart { .. }
                        | Value::FramePointer { .. }
                        | Value::InteriorRef(_)
                        | Value::PointerView { .. }
                        | Value::PointerOffset { .. } => {
                            let concrete =
                                pointer_pointee(from).ok_or_else(|| unsupported_view(range))?;
                            if self.sigs.metadata(concrete) == flux_ty::Metadata::VTable
                                || flux_solve::object_unsize(self.sigs, concrete, object).is_none()
                            {
                                return Err(unsupported_view(range));
                            }
                            Ok(Value::DynPointer {
                                pointer: Arc::new(value),
                                concrete,
                                object,
                                mutable,
                            })
                        }
                        Value::RawAddr(_) if matches!(to.kind(), TyKind::RawPtr(..)) => {
                            let concrete =
                                pointer_pointee(from).ok_or_else(|| unsupported_view(range))?;
                            if self.sigs.metadata(concrete) == flux_ty::Metadata::VTable
                                || flux_solve::object_unsize(self.sigs, concrete, object).is_none()
                            {
                                return Err(unsupported_view(range));
                            }
                            Ok(Value::DynPointer {
                                pointer: Arc::new(value),
                                concrete,
                                object,
                                mutable,
                            })
                        }
                        _ => Err(error(
                            range,
                            "trait object pointer representation is not supported in constants"
                                .into(),
                        )),
                    };
                }
                if let Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } = &value
                {
                    if let (Some(TyKind::Array(element, count)), Some(TyKind::Slice(target))) = (
                        pointer_pointee(from).map(Ty::kind),
                        pointer_pointee(to).map(Ty::kind),
                    ) && element == target
                        && let Some(len) = count.as_usize()
                    {
                        return Ok(Value::PointerOffset {
                            pointer: pointer.clone(),
                            source: *source,
                            offset: *offset,
                            target: to,
                            len: Some(len),
                        });
                    }
                    return Err(unsupported_view(range));
                }
                if matches!(value, Value::PointerView { .. })
                    && let (Some(TyKind::Array(element, count)), Some(TyKind::Slice(target))) = (
                        pointer_pointee(from).map(Ty::kind),
                        pointer_pointee(to).map(Ty::kind),
                    )
                    && element == target
                    && let Some(len) = count.as_usize()
                {
                    let (pointer, source, offset) = self.pointer_origin(value, from, range)?;
                    let view = Value::PointerOffset {
                        pointer: Arc::new(pointer),
                        source,
                        offset,
                        target: to,
                        len: Some(len),
                    };
                    return self.slice_from_pointer(view, from, len, to, range);
                }
                if matches!(value, Value::RawAddr(_) | Value::PointerView { .. }) {
                    return Err(error(
                        range,
                        "unsizing raw addresses or reinterpreted pointers in constants is not supported yet".into(),
                    ));
                }
                Ok(value)
            }
            Rvalue::Subslice { slice, start, end } => {
                let mutable = matches!(
                    body.operand_ty(slice, self.sigs).subst(generics).kind(),
                    TyKind::Ref(flux_ty::Mutability::Mut, _)
                        | TyKind::RawPtr(flux_ty::Mutability::Mut, _)
                );
                let value = self.operand(body, locals, generics, slice, range)?;
                let start = self.operand(body, locals, generics, start, range)?;
                let end = self.operand(body, locals, generics, end, range)?;
                let (Value::Int { bits: start, .. }, Value::Int { bits: end, .. }) = (start, end)
                else {
                    return Err(error(
                        range,
                        "constant subslice bounds must be integers".into(),
                    ));
                };
                let source_ty = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(slice, self.sigs).subst(generics),
                );
                self.subslice_value(
                    value,
                    start as usize,
                    end as usize,
                    source_ty,
                    mutable,
                    range,
                )
            }
            Rvalue::Ref { .. } => Err(error(
                range,
                "mutable references in constants are not supported yet".to_owned(),
            )),
            Rvalue::Cast(op, to) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let from = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(op, self.sigs).subst(generics),
                );
                let target =
                    flux_solve::traits::normalize(self.items, self.sigs, &[], to.subst(generics));
                if self.is_runtime() {
                    if let Value::DynPointer {
                        pointer,
                        concrete,
                        mutable,
                        ..
                    } = &value
                        && let TyKind::RawPtr(_, pointee) = target.kind()
                        && !self.sigs.is_unsized(pointee)
                    {
                        return Ok(pointer_view(
                            (**pointer).clone(),
                            Ty::raw_ptr(*mutable, *concrete),
                            target,
                        ));
                    }
                    if pointer_pointee(from).is_some_and(|pointee| self.interior_cell(pointee))
                        && matches!(target.kind(), TyKind::RawPtr(flux_ty::Mutability::Mut, _))
                        && let Some(pointer) =
                            self.runtime_cell_cast(&value, from, target, range)?
                    {
                        return Ok(pointer);
                    }
                    if (from.is_pointer() || matches!(from.kind(), TyKind::FnPtr(_)))
                        && let Some(ty) = target.scalar_int()
                    {
                        let bits = self.runtime_address(value, from, true, range)?;
                        return Ok(Value::Int {
                            bits: truncate(u128::from(bits), ty),
                            ty,
                        });
                    }
                    if let Value::Int { bits, ty } = value
                        && matches!(target.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee))
                    {
                        return Ok(self.runtime_from_address(sign_extend(bits, ty) as u64, target));
                    }
                }
                if let Some(view) = self.frame_slice_view(&value, from, target, range)? {
                    return Ok(view);
                }
                // A pointer as another points to the same value.
                if target.is_pointer() {
                    if matches!(target.kind(), TyKind::RawPtr(_, inner) if self.sigs.is_unsized(inner))
                        && matches!(value, Value::Int { .. } | Value::RawAddr(_))
                    {
                        return Err(error(
                            range,
                            "unsizing raw addresses or reinterpreted pointers in constants is not supported yet".into(),
                        ));
                    }
                    return match value {
                        Value::Int { bits, ty } if matches!(target.kind(), TyKind::RawPtr(..)) => {
                            Ok(Value::RawAddr(
                                truncate(sign_extend(bits, ty) as u128, IntTy::Usize) as u64,
                            ))
                        }
                        Value::Function(_)
                        | Value::DynPointer { .. }
                        | Value::RawAddr(_)
                        | Value::Ref(_)
                        | Value::InteriorRef(_)
                        | Value::Static(_)
                        | Value::StaticPart { .. }
                        | Value::PointerOffset { .. }
                        | Value::PointerView { .. }
                        | Value::FramePointer { .. } => Ok(pointer_view(value, from, target)),
                        _ => Err(error(
                            range,
                            "integers cast to pointers in constants are not supported yet"
                                .to_owned(),
                        )),
                    };
                }
                if let Value::Function(_)
                | Value::DynPointer { .. }
                | Value::Ref(_)
                | Value::InteriorRef(_)
                | Value::Static(_)
                | Value::StaticPart { .. }
                | Value::RawAddr(_)
                | Value::PointerOffset { .. }
                | Value::PointerView { .. }
                | Value::FramePointer { .. } = value
                {
                    return Err(error(
                        range,
                        "pointers cannot be cast to integers during const eval".to_owned(),
                    ));
                }
                if let Some(result) = float_cast(&value, target) {
                    return Ok(result);
                }
                let bits = match value {
                    Value::Uninit(_) => {
                        return Err(error(range, "use of an uninitialized value".into()));
                    }
                    Value::Float { .. } => unreachable!("typed numeric cast"),
                    Value::Int { bits, ty } => sign_extend(bits, ty) as u128,
                    Value::Bool(b) => u128::from(b),
                    Value::Function(_)
                    | Value::ByteFill { .. }
                    | Value::DynPointer { .. }
                    | Value::Aggregate(_)
                    | Value::Variant { .. }
                    | Value::Union { .. }
                    | Value::UnionBytes(_)
                    | Value::Memory { .. }
                    | Value::Static(_)
                    | Value::StaticPart { .. }
                    | Value::RawAddr(_)
                    | Value::Ref(_)
                    | Value::InteriorRef(_)
                    | Value::PointerOffset { .. }
                    | Value::PointerView { .. }
                    | Value::FramePointer { .. } => {
                        return Err(error(
                            range,
                            "this constant value cannot be cast to a scalar".into(),
                        ));
                    }
                };
                let to = target
                    .scalar_int()
                    .expect("casts are to integers or `char`");
                Ok(Value::Int {
                    bits: truncate(bits, to),
                    ty: to,
                })
            }
            Rvalue::UnaryOp(op, operand) => {
                match (op, self.operand(body, locals, generics, operand, range)?) {
                    (UnOp::Neg, Value::Float { bits, ty }) => Ok(Value::Float {
                        bits: bits ^ (1u64 << (ty.bits() - 1)),
                        ty,
                    }),
                    (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    (UnOp::Not, Value::Int { bits, ty }) => Ok(Value::Int {
                        bits: truncate(!bits, ty),
                        ty,
                    }),
                    (UnOp::Neg, value @ Value::Int { bits, ty }) => {
                        if ty.is_signed() && bits == min_bits(ty) && !wrapping {
                            return Err(error(
                                range,
                                format!(
                                    "attempt to negate `{}`, which would overflow",
                                    show(&value)
                                ),
                            ));
                        }
                        Ok(Value::Int {
                            bits: truncate(bits.wrapping_neg(), ty),
                            ty,
                        })
                    }
                    _ => unreachable!("type checking allows no other unary operations"),
                }
            }
            Rvalue::BinaryOp(op, l, r) => {
                let pointer = body.operand_ty(l, self.sigs).subst(generics);
                if matches!(pointer.kind(), TyKind::RawPtr(..)) {
                    if self.is_runtime() {
                        let left = self.operand(body, locals, generics, l, range)?;
                        let right = self.operand(body, locals, generics, r, range)?;
                        return self.runtime_pointer_cmp(*op, left, right, pointer, range);
                    }
                    return Err(error(
                        range,
                        "pointers cannot be reliably compared during const eval".into(),
                    ));
                }
                let l = self.operand(body, locals, generics, l, range)?;
                let r = self.operand(body, locals, generics, r, range)?;
                let result = if wrapping {
                    wrapping_binary(*op, &l, &r)
                } else {
                    binary(*op, &l, &r)
                };
                result.map_err(|message| error(range, message))
            }
        }
    }
}
