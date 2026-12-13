//! Promotion qualification, escaping borrow checks, layout queries, and enum discriminants.

use super::*;

impl Evaluator<'_> {
    pub(super) fn inline_interior(&self, value: &Value, ty: Ty) -> bool {
        self.inline_lang(value, ty, &["cell", "ref_cell", "unsafe_cell"])
    }

    pub(super) fn inline_lang(&self, value: &Value, ty: Ty, langs: &[&str]) -> bool {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        if let TyKind::Adt(adt, _) = ty.kind()
            && langs
                .iter()
                .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
        {
            return true;
        }
        match value {
            Value::Aggregate(fields) => {
                if let TyKind::Array(elem, _) | TyKind::Slice(elem) = ty.kind() {
                    fields.iter().any(|v| self.inline_lang(v, elem, langs))
                } else {
                    flux_solve::fields(self.sigs, ty).is_some_and(|types| {
                        fields
                            .iter()
                            .zip(types)
                            .any(|(v, &t)| self.inline_lang(v, t, langs))
                    })
                }
            }
            Value::Union { field, value } => flux_solve::fields(self.sigs, ty)
                .and_then(|types| types.get(*field as usize))
                .is_some_and(|&ty| self.inline_lang(value, ty, langs)),
            Value::Variant { index, fields, .. } => {
                flux_solve::variant_fields(self.sigs, ty, *index).is_some_and(|types| {
                    fields
                        .iter()
                        .zip(types)
                        .any(|(v, &t)| self.inline_lang(v, t, langs))
                })
            }
            _ => false,
        }
    }

    pub(super) fn check_escaping_borrows(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        match value {
            Value::FramePointer { .. } => return Err(error(range,
                "reference to local storage cannot escape constant evaluation".into())),

            Value::PointerOffset { pointer, source, target, .. } => {
                self.check_escaping_borrows(pointer,*source,range)?;
                if matches!(ty.kind(),TyKind::Ref(..)) { self.pointer_value(value,*target,ty,range)?; }
            }
            Value::PointerView { pointer, source, target } => {
                self.check_escaping_borrows(pointer, *source, range)?;
                if let TyKind::Ref(_, pointee) = ty.kind() {
                    // A cast cannot introduce mutable storage into an existing
                    // allocation. Ordinary static Cell field borrows retain
                    // their original type and do not need a PointerView.
                    if flux_solve::traits::has_interior_mutability(self.items, self.sigs, pointee) {
                        return Err(error(range, "references to reinterpreted interior-mutable storage in constants are not supported yet".into()));
                    }
                    self.pointer_value(pointer, *source, *target, range)?;
                }
            }
            Value::StaticPart{id,path}=>{
                if let TyKind::Ref(_,target)=ty.kind(){self.check_static_address(*id,path,target,range)?;}
            }
            Value::DynPointer { pointer, concrete, mutable, .. } => {
                let source = match ty.kind() {
                    TyKind::RawPtr(..) => Ty::raw_ptr(*mutable, *concrete),
                    _ => Ty::new(TyKind::Ref(*mutable, *concrete)),
                };
                self.check_escaping_borrows(pointer, source, range)?;
            }
            Value::InteriorRef(_) => return Err(error(range,
                "shared borrow of a temporary with interior mutability cannot escape constant evaluation".into())),
            Value::Ref(inner) => {
                let target = match ty.kind() {
                    TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => t,
                    _ => Ty::ERROR,
                };
                if matches!(ty.kind(), TyKind::Ref(..)) && self.inline_interior(inner, target) {
                    return Err(error(range, "shared borrow of a temporary with interior mutability cannot escape constant evaluation".into()));
                }
                self.check_escaping_borrows(inner, target, range)?;
            }
            Value::Memory { bytes, .. } => {
                if bytes.has_partial_pointers() {
                    return Err(error(range, "encountered partial pointer in final value of constant".into()));
                }
                for (_, ty, value) in bytes.pointers() {
                    self.check_escaping_borrows(value, ty, range)?;
                }
            }
            Value::Union { field, value } => {
                let types = flux_solve::fields(self.sigs, ty).ok_or_else(|| unsupported_view(range))?;
                let ty = *types.get(*field as usize).ok_or_else(|| unsupported_view(range))?;
                self.check_escaping_borrows(value, ty, range)?;
            }
            Value::Aggregate(fields) => {
                let element = match ty.kind() {
                    TyKind::Array(elem, _) | TyKind::Slice(elem) => Some(elem),
                    _ => None,
                };
                let types = flux_solve::fields(self.sigs, ty);
                for (i, field) in fields.iter().enumerate() {
                    // A raw-pointer cast can erase the original aggregate
                    // type. Its stored borrow origins must still be checked.
                    let ty = element
                        .or_else(|| types.and_then(|types| types.get(i).copied()))
                        .unwrap_or(Ty::ERROR);
                    self.check_escaping_borrows(field, ty, range)?;
                }
            }
            Value::Variant { index, fields, .. } => {
                let types = flux_solve::variant_fields(self.sigs, ty, *index);
                for (i, field) in fields.iter().enumerate() {
                    let ty = types
                        .and_then(|types| types.get(i).copied())
                        .unwrap_or(Ty::ERROR);
                    self.check_escaping_borrows(field, ty, range)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Read-only expressions may be promoted; runtime inputs and mutable
    /// places must retain frame identity. The linear worklist also handles
    /// temporaries whose definitions are in later-numbered basic blocks.
    pub(super) fn temporary_flags(&mut self, body: &Body) -> Rc<[u8]> {
        const PURE: u8 = 1;
        const EXTENDED: u8 = 2;
        const WRITTEN: u8 = 4;
        let key = std::ptr::from_ref(body) as usize;
        if let Some(flags) = self.promotion_flags.get(&key) {
            return flags.clone();
        }
        let n = body.locals.len();
        let mut flags = vec![0u8; n];
        let mut definitions = vec![None; n];
        let mut counts = vec![0u8; n];
        let mut type_calls = vec![false; n];
        let extended = body.owner.is_none() && body.upvars.is_none();
        if extended {
            for (id, decl) in body.locals.iter() {
                if decl.kind.is_temp() {
                    flags[id.index()] |= EXTENDED;
                }
            }
        }
        for block in body.blocks.values() {
            for statement in &block.statements {
                match &statement.kind {
                    StatementKind::Assign(place, value) => {
                        let i = place.local.index();
                        counts[i] = counts[i].saturating_add(1);
                        if place.projection.is_empty() {
                            definitions[i] = Some(value);
                        } else {
                            flags[i] |= WRITTEN;
                        }
                    }
                    StatementKind::StorageDead(local) => flags[local.index()] &= !EXTENDED,
                    _ => {}
                }
            }
            if let TerminatorKind::Call { func, dest, .. } = &block.terminator.kind {
                let i = dest.local.index();
                counts[i] = counts[i].saturating_add(1);
                type_calls[i] = dest.projection.is_empty() && self.is_type_intrinsic(*func);
            }
        }
        let mut pending = vec![0usize; n];
        let mut uses = vec![Vec::new(); n];
        let mut ready = Vec::new();
        for (local, decl) in body.locals.iter() {
            let i = local.index();
            if counts[i] > 1 {
                flags[i] |= WRITTEN;
            }
            if counts[i] != 1
                || flags[i] & WRITTEN != 0
                || !(decl.kind.is_temp() || matches!(decl.kind, crate::LocalKind::Static(_)))
            {
                continue;
            }
            let mut deps = Vec::new();
            let mut add_place = |place: &Place, deref: bool| {
                if !deref && place.projection.contains(&ProjectionElem::Deref) {
                    return false;
                }
                deps.push(place.local);
                for elem in place.projection.iter() {
                    if let ProjectionElem::Index(local) = elem {
                        deps.push(*local);
                    }
                }
                true
            };
            let mut add_operand = |operand: &Operand| match operand {
                Operand::Const(_) => true,
                Operand::Copy(place) | Operand::Move(place) => add_place(place, false),
            };
            let eligible = if type_calls[i] {
                true
            } else {
                match definitions[i] {
                    Some(
                        Rvalue::Use(op)
                        | Rvalue::UnaryOp(_, op)
                        | Rvalue::Cast(op, _)
                        | Rvalue::Unsize(op, _),
                    ) => add_operand(op),
                    Some(Rvalue::BinaryOp(_, a, b)) => add_operand(a) && add_operand(b),
                    Some(Rvalue::Aggregate(_, ops)) => ops.iter().all(&mut add_operand),
                    Some(Rvalue::Repeat(op, _)) => add_operand(op),
                    Some(Rvalue::Ref {
                        mutability: flux_ty::Mutability::Not,
                        place,
                        ..
                    }) => add_place(place, true),
                    Some(Rvalue::Len { place, .. })
                        if matches!(body.place_ty(place, self.sigs).kind(), TyKind::Array(..)) =>
                    {
                        true
                    }
                    Some(Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place)) => {
                        add_place(place, false)
                    }
                    _ => false,
                }
            };
            if !eligible {
                continue;
            }
            pending[i] = deps.len();
            if deps.is_empty() {
                flags[i] |= PURE;
                ready.push(local);
            }
            for dep in deps {
                uses[dep.index()].push(local);
            }
        }
        while let Some(local) = ready.pop() {
            for &user in &uses[local.index()] {
                let i = user.index();
                pending[i] -= 1;
                if pending[i] == 0 {
                    flags[i] |= PURE;
                    ready.push(user);
                }
            }
        }
        let flags: Rc<[_]> = flags.into();
        self.promotion_flags.insert(key, flags.clone());
        flags
    }

    pub(super) fn local_origin(&mut self, local: crate::Local, mutable: bool) -> LocalOrigin {
        let frame = self.local_borrows.last_mut().unwrap();
        frame.resize(frame.len().max(local.index() + 1), None);
        let entry = frame[local.index()].get_or_insert_with(|| {
            let origin = LocalOrigin {
                token: self.next_borrow,
                mutable,
            };
            self.next_borrow += 1;
            origin
        });
        if mutable {
            entry.mutable = true;
        }
        *entry
    }

    /// The discriminant of variant `variant` of enum `strukt`, as bits:
    /// a literal's, or its constant's value plus the variants since.
    pub fn discriminant(
        &mut self,
        strukt: flux_hir::StructId,
        variant: u32,
    ) -> Result<u128, EvalError> {
        let int = flux_ty::discriminant_ty(self.items, strukt);
        let variants = self.items.structs[strukt]
            .variants
            .as_ref()
            .expect("an enum");
        match variants[variant as usize].discriminant {
            flux_hir::Discriminant::Value(value) => Ok(truncate(value as u128, int)),
            flux_hir::Discriminant::Const { konst, offset } => match self.eval_const(konst)? {
                Value::Int { bits, .. } => Ok(truncate(bits.wrapping_add(u128::from(offset)), int)),
                _ => unreachable!("discriminants are integers"),
            },
        }
    }

    pub(super) fn is_type_intrinsic(&self, func: FunctionId) -> bool {
        let data = &self.items.functions[func];
        matches!(
            data.intrinsic,
            Some(
                flux_hir::Intrinsic::SizeOf
                    | flux_hir::Intrinsic::AlignOf
                    | flux_hir::Intrinsic::NeedsDrop
                    | flux_hir::Intrinsic::DiscriminantIsSigned
                    | flux_hir::Intrinsic::TypeId
            )
        )
    }

    /// `size_of::<T>()`, `align_of::<T>()` or `needs_drop::<T>()` into
    /// `dest`, then `target`: out of line, so that the frames of
    /// recursive evaluation stay small.
    #[inline(never)]
    pub(super) fn type_intrinsic(
        &mut self,
        (func, generic_args, generics): (FunctionId, GenericArgs, GenericArgs),
        body: &Body,
        locals: &mut [Option<Value>],
        dest: &Place,
        target: Option<crate::BasicBlock>,
        range: TextRange,
    ) -> Result<crate::BasicBlock, EvalError> {
        let name = self.items.functions[func].name;
        let ty = subst_list(generic_args, generics)
            .first()
            .copied()
            .unwrap_or(Ty::ERROR);
        let ty = flux_solve::traits::normalize(
            self.items,
            self.sigs,
            &[],
            flux_solve::traits::reveal(self.sigs, ty),
        );
        if !matches!(name.as_str(), "discriminant_is_signed" | "type_id") {
            self.check_field_layout_dependency(ty, range)?;
        }
        let value = if name.as_str() == "type_id" {
            Value::Int {
                bits: flux_solve::type_identity::of(self.items, self.sigs, ty)
                    .map_err(|message| error(range, message.into()))?,
                ty: IntTy::U128,
            }
        } else if name.as_str() == "discriminant_is_signed" {
            Value::Bool(
                self.sigs
                    .discriminant_ty(flux_solve::traits::normalize(
                        self.items,
                        self.sigs,
                        &[],
                        ty,
                    ))
                    .is_some_and(IntTy::is_signed),
            )
        } else if name.as_str() == "needs_drop" {
            Value::Bool(flux_solve::traits::needs_drop(
                self.items,
                self.sigs,
                &[],
                ty,
            ))
        } else {
            let layout = self.layout_of(ty, range)?;
            if !layout.exact {
                return Err(error(
                    range,
                    format!("`{name}` of `{ty}` is not supported yet"),
                ));
            }
            let value = if name.as_str() == "size_of" {
                if layout.size >= crate::layout::TOO_BIG {
                    return Err(error(range, crate::layout::too_big(ty)));
                }
                layout.size
            } else {
                layout.align
            };
            Value::Int {
                bits: u128::from(value),
                ty: IntTy::Usize,
            }
        };
        self.frame_assign(body, locals, generics, dest, value, range)?;
        target.ok_or_else(|| error(range, "entering unreachable code".to_owned()))
    }

    /// Check queries against ADT fields whose array lengths are being evaluated.
    pub(super) fn check_field_layout_dependency(
        &self,
        ty: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        for instance in &self.in_progress {
            if let Some(owner) = self.items.consts[instance.konst]
                .anon
                .and_then(|a| a.self_adt)
            {
                match flux_ty::const_dependencies::stores_adt(self.items, self.sigs, ty, owner) {
                    Ok(false) => {}
                    Ok(true) => return Err(error(
                        range,
                        "cycle detected when evaluating an ADT field constant's layout dependency"
                            .into(),
                    )),
                    Err(message) => return Err(error(range, message.into())),
                }
            }
        }
        Ok(())
    }

    /// The layout of `ty`, with the discriminants of the enums it holds evaluated.
    pub(super) fn layout_of(
        &mut self,
        ty: Ty,
        range: TextRange,
    ) -> Result<crate::layout::Layout, EvalError> {
        let ty = flux_solve::traits::normalize(
            self.items,
            self.sigs,
            &[],
            flux_solve::traits::reveal(self.sigs, ty),
        );
        let known = self.layout_discriminants(ty, range)?;
        let layouts = crate::layout::Layouts::new(self.items, self.sigs, &known);
        Ok((*layouts.of(ty)).clone())
    }

    pub(super) fn layout_discriminants(
        &mut self,
        ty: Ty,
        range: TextRange,
    ) -> Result<crate::Discriminants, EvalError> {
        self.check_field_layout_dependency(ty, range)?;
        let mut enums = Vec::new();
        let mut stack = vec![ty];
        let mut seen = FxHashSet::default();
        while let Some(ty) = stack.pop() {
            if !seen.insert(ty) {
                continue;
            }
            match ty.kind() {
                flux_ty::TyKind::Array(elem, _) => stack.push(elem),
                flux_ty::TyKind::Adt(adt, _) => {
                    if self.items.structs[adt.strukt].has_const_discriminants() {
                        enums.push(adt.strukt);
                    }
                    stack.extend(flux_solve::contents(self.sigs, ty).unwrap_or_default());
                }
                _ => stack.extend(flux_solve::contents(self.sigs, ty).unwrap_or_default()),
            }
        }
        let mut known = crate::Discriminants::new();
        for strukt in enums {
            self.layout(strukt, range)?;
            if let Ok(values) = self.discriminants(strukt) {
                known.insert(strukt, values);
            }
        }
        Ok(known)
    }

    pub(super) fn pointee_layout(
        &mut self,
        pointer: &Value,
        pointer_ty: Ty,
        range: TextRange,
    ) -> Result<(u64, u64), EvalError> {
        let mut ty = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        match self.sigs.metadata(ty) {
            flux_ty::Metadata::Length => {
                let len = self.slice_pointer_len(pointer, pointer_ty, range)?;
                let known = self.layout_discriminants(ty, range)?;
                let layouts = crate::layout::Layouts::new(self.items, self.sigs, &known);
                let tail = self.sigs.structural_tail(ty);
                if !layouts.of(ty).exact
                    || matches!(tail.kind(), TyKind::Slice(element) if !layouts.of(element).exact)
                {
                    return Err(unsupported_view(range));
                }
                let (prefix, stride, align) = layouts
                    .length_layout(ty)
                    .ok_or_else(|| unsupported_view(range))?;
                let size = len
                    .checked_mul(stride)
                    .and_then(|bytes| prefix.checked_add(bytes))
                    .and_then(|bytes| bytes.checked_add(align - 1))
                    .map(|bytes| bytes & !(align - 1))
                    .filter(|&bytes| bytes <= i64::MAX as u64)
                    .ok_or_else(|| error(range, "constant dynamic size overflows isize".into()))?;
                return Ok((size, align));
            }
            flux_ty::Metadata::VTable if ty.is_dyn() => {
                let mut pointer = pointer;
                while let Value::PointerView { pointer: inner, .. } = pointer {
                    pointer = inner;
                }
                let Value::DynPointer { concrete, .. } = pointer else {
                    return Err(unsupported_view(range));
                };
                ty = *concrete;
            }
            flux_ty::Metadata::Thin => {}
            _ => return Err(unsupported_view(range)),
        }
        let layout = self.view_layout(ty, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        Ok((layout.size, layout.align))
    }

    /// Every discriminant of enum `strukt`, as bits, evaluated: what
    /// making a value of it or matching on it needs.
    pub fn discriminants(&mut self, strukt: flux_hir::StructId) -> Result<Box<[u128]>, EvalError> {
        if let Some(result) = self.discriminants.get(&strukt) {
            return result.clone();
        }
        if let Some(values) = self
            .imported_discriminants
            .and_then(|table| table.get(strukt))
        {
            return Ok(values.clone());
        }
        let count = self.items.structs[strukt].variant_count() as u32;
        let result: Result<Box<[u128]>, EvalError> =
            (0..count).map(|v| self.discriminant(strukt, v)).collect();
        self.discriminants.insert(strukt, result.clone());
        result
    }

    /// The discriminants of enum `strukt`, needed at `range`; another
    /// constant's errors are its own.
    pub(super) fn layout(
        &mut self,
        strukt: flux_hir::StructId,
        range: TextRange,
    ) -> Result<(), EvalError> {
        if !self.items.structs[strukt].has_const_discriminants() {
            return Ok(());
        }
        self.discriminants(strukt)
            .map(drop)
            .map_err(|e| used(e, range, false))
    }

    /// The discriminants of the enums `body` matches on, which rustc
    /// needs to build it.
    pub(super) fn switched(&mut self, body: &Body) -> Result<(), EvalError> {
        for data in body.blocks.values() {
            if let TerminatorKind::SwitchInt {
                variants: Some(strukt),
                ..
            } = data.terminator.kind
            {
                self.layout(strukt, data.terminator.range)?;
            }
        }
        Ok(())
    }
}
