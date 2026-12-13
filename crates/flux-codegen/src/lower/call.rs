//! Call ABI lowering, virtual dispatch, dyn intrinsics and panic blocks.

use super::*;

/// Runtime storage and convention for one call's result.
pub(super) struct CallResult {
    pub(super) ty: Ty,
    pub(super) sret: Option<(Value, Layout)>,
    pub(super) convention: Convention,
}

/// Locates the vtable leaf inside an object receiver type (such as `&dyn Trait`,
/// `Box<dyn Trait, A>`, `Rc<dyn Trait>`, or `Pin<Box<dyn Trait, A>>`) and
/// collects the concrete types of all remaining receiver leaves in field order.
pub(super) fn split_vtable_receiver(sigs: &Signatures, ty: Ty) -> Option<(usize, TypeLeaves)> {
    pub(super) fn visit(
        sigs: &Signatures,
        ty: Ty,
        cursor: &mut usize,
        vtable_index: &mut Option<usize>,
        thin: &mut TypeLeaves,
    ) {
        if is_memory(sigs, ty) {
            thin.push(address_leaf());
            *cursor += 1;
            return;
        }
        if is_fat(sigs, ty) {
            thin.push(address_leaf());
            *cursor += 1;
            if vtable_index.is_none() && is_dyn_ptr(sigs, ty) {
                *vtable_index = Some(*cursor);
            } else {
                thin.push(metadata_leaf(sigs, ty));
            }
            *cursor += 1;
            return;
        }
        if let Some(variants) = flux_solve::variants(sigs, ty) {
            if !variants.is_empty() {
                thin.push(Ty::int(discriminant(sigs, ty)));
                *cursor += 1;
            }
            for fields in variants {
                for &field in fields {
                    visit(sigs, field, cursor, vtable_index, thin);
                }
            }
            return;
        }
        match flux_solve::fields(sigs, ty) {
            Some(fields) => {
                for &field in fields {
                    visit(sigs, field, cursor, vtable_index, thin);
                }
            }
            None if keel_type(ty).is_some() => {
                thin.push(ty);
                *cursor += 1;
            }
            None => {}
        }
    }
    let mut cursor = 0;
    let mut vtable_index = None;
    let mut thin = TypeLeaves::new();
    visit(sigs, ty, &mut cursor, &mut vtable_index, &mut thin);
    vtable_index.map(|index| (index, thin))
}

impl Lower<'_, '_, '_> {
    /// A call returning a `ret`, with arguments `args`, its result
    /// stored in `dest`, continuing at `target`: `make` makes the call
    /// instruction from the argument values, an `sret` pointer first.
    pub(super) fn call_abi(
        &mut self,
        convention: Convention,
        ret: Ty,
        args: &[flux_mir::Operand],
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
        make: Call,
    ) {
        let dest_slot = self.slots[dest.local.index()];
        let arg_reads_local = |local: Local| {
            args.iter()
                .any(|arg| matches!(arg, Operand::Copy(p) | Operand::Move(p) if p.local == local))
        };
        let arg_aliases_dest = args.iter().any(|arg| {
            matches!(
                arg,
                Operand::Copy(p) | Operand::Move(p)
                    if p.local == dest.local
                        || (dest_slot.is_some() && self.slots[p.local.index()] == dest_slot)
            )
        });
        let can_use_result = dest.projection.is_empty() && !arg_aliases_dest;
        let direct = can_use_result && self.direct_sret[dest.local.index()];
        // Matching Rust conventions and result types use the same slot layout.
        // The abort restriction excludes unwind continuations.
        let forward = self.sret.is_some()
            && !arg_reads_local(Body::RETURN)
            && (direct
                || can_use_result && dest.local == Body::RETURN && self.return_slot_unborrowed)
            && self.convention == convention
            && !convention.is_c()
            && self.ctx.panic_strategy == flux_mir::PanicStrategy::Abort
            && self.body.locals[Body::RETURN].ty == ret
            && matches!(make, Call::Direct { .. })
            && target.is_some_and(|target| self.returns_call_result(target, dest.local));
        let sret = if forward {
            self.sret.clone()
        } else {
            self.sret_for(ret, direct.then_some(dest), convention)
        };
        let mut values: Values = sret.iter().map(|(pointer, _)| *pointer).collect();
        for arg in args {
            let ty = self.body.operand_ty(arg, self.sigs);
            values.extend(self.argument(arg, ty, convention));
        }
        if forward {
            self.emit_call(make, &values);
            self.b.ins().return_(&[]);
            return;
        }
        self.finish_call(
            CallResult {
                ty: ret,
                sret,
                convention,
            },
            values,
            dest,
            target,
            make,
        );
    }

    /// Follows an immediate return that only transfers the whole call result.
    pub(super) fn returns_call_result(
        &self,
        mut block: flux_mir::BasicBlock,
        mut result: flux_mir::Local,
    ) -> bool {
        // Keep scanning bounded even if several calls share a continuation.
        for _ in 0..8 {
            let data = &self.body.blocks[block];
            for statement in &data.statements {
                match &statement.kind {
                    StatementKind::StorageDead(local) if *local != result => {}
                    StatementKind::Assign(
                        to,
                        Rvalue::Use(Operand::Copy(from) | Operand::Move(from)),
                    ) if to.local == Body::RETURN
                        && to.projection.is_empty()
                        && from.local == result
                        && from.projection.is_empty() =>
                    {
                        result = Body::RETURN;
                    }
                    _ => return false,
                }
            }
            match data.terminator.kind {
                TerminatorKind::Goto(target) => block = target,
                TerminatorKind::Return => return result == Body::RETURN,
                _ => return false,
            }
        }
        false
    }

    /// Marshal a Rust argument using a private temporary for an indirectly
    /// passed scalar aggregate, so its bytes never alias another argument.
    pub(super) fn rust_argument(&mut self, arg: &Operand) -> Values {
        let ty = self.body.operand_ty(arg, self.sigs);
        self.argument(arg, ty, Convention::RustReified)
    }

    pub(super) fn encode_c_scalar(&mut self, values: &[Value], ty: Ty, scalar: Ty) -> Value {
        let pointer = self.new_slot(ty);
        self.store(pointer, ty, values);
        self.load(Location::Memory(pointer), scalar)[0]
    }

    pub(super) fn decode_c_scalar(&mut self, value: Value, scalar: Ty, ty: Ty) -> Values {
        let pointer = self.new_slot(ty);
        self.store(pointer, scalar, &[value]);
        self.load(Location::Memory(pointer), ty)
    }

    pub(super) fn argument(&mut self, arg: &Operand, ty: Ty, convention: Convention) -> Values {
        let mode = convention.argument(self.sigs, &self.ctx.layouts, ty, self.ctx.target);
        if matches!(mode, Argument::Ignore) {
            return Values::new();
        }
        let values = self.operand(arg);
        match mode {
            Argument::Scalar(scalar) => smallvec![self.encode_c_scalar(&values, ty, scalar)],
            Argument::Indirect => {
                let pointer = self.new_slot(ty);
                self.store(pointer, ty, &values);
                smallvec![pointer]
            }
            Argument::ByVal(_) if !is_memory(self.sigs, ty) => {
                let pointer = self.new_slot(ty);
                self.store(pointer, ty, &values);
                smallvec![pointer]
            }
            _ => values,
        }
    }

    /// Memory for a call's result of type `ret`, if it is returned
    /// through memory.
    pub(super) fn sret_for(
        &mut self,
        ret: Ty,
        dest: Option<&Place>,
        convention: Convention,
    ) -> Option<(Value, Layout)> {
        let kind = convention.result(self.sigs, &self.ctx.layouts, ret, self.ctx.target);
        match kind {
            Return::Sret(layout) | Return::Memory(layout) => {
                let align = layout.align().max(self.ctx.layouts.of(ret).align);
                let address = if is_memory(self.sigs, ret)
                    && let Some(dest) = dest
                {
                    let (Location::Memory(address), _) = self.locate(dest) else {
                        unreachable!("memory return destination");
                    };
                    address
                } else {
                    self.aligned_slot(layout.size(), align)
                };
                Some((address, layout))
            }
            Return::Values(_) => None,
        }
    }

    /// [`Self::call`] with the arguments' leaves given: `first`, then
    /// `rest`.
    pub(super) fn call_values(
        &mut self,
        ret: Ty,
        first: Value,
        rest: Values,
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
        make: Call,
    ) {
        let sret = self.sret_for(ret, None, Convention::RustReified);
        let mut values: Values = sret.iter().map(|(pointer, _)| *pointer).collect();
        values.push(first);
        values.extend(rest);
        self.finish_call(
            CallResult {
                ty: ret,
                sret,
                convention: Convention::RustReified,
            },
            values,
            dest,
            target,
            make,
        );
    }

    /// The call instruction `make` makes from `values`, its result
    /// stored in `dest` (through `sret` if given), continuing at
    /// `target`.
    pub(super) fn finish_call(
        &mut self,
        result: CallResult,
        values: Values,
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
        make: Call,
    ) {
        let CallResult {
            ty: ret,
            sret,
            convention,
        } = result;
        let memory = is_memory(self.sigs, ret);
        let call = self.emit_call(make, &values);
        // A call that does not return stores nothing: its destination may
        // be of any type (a `match` arm calling `panic`).
        if target.is_some() {
            let results = match &sret {
                Some((pointer, _)) if convention.is_c() => {
                    self.load(Location::Memory(*pointer), ret)
                }
                Some((pointer, _)) if memory => smallvec![*pointer],
                Some((pointer, layout)) => self.load_leaves(*pointer, layout),
                None if convention.is_c()
                    && abi::c_scalar(self.sigs, &self.ctx.layouts, ret).is_some() =>
                {
                    let scalar = abi::c_scalar(self.sigs, &self.ctx.layouts, ret).unwrap();
                    let value = self.b.function().inst_results(call)[0];
                    self.decode_c_scalar(value, scalar, ret)
                }
                None => self
                    .b
                    .function()
                    .inst_results(call)
                    .iter()
                    .copied()
                    .collect(),
            };
            self.write(dest, &results);
        }
        match target {
            Some(target) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            None => {
                self.b.ins().trap();
            }
        }
    }

    /// The leaves of a value laid out as `layout` at `pointer`.
    pub(super) fn load_leaves(&mut self, pointer: Value, layout: &Layout) -> Values {
        layout
            .leaves()
            .into_iter()
            .map(|(offset, ty)| {
                let address = self.offset(pointer, offset);
                self.b.ins().load_with_flags(
                    ty,
                    address,
                    address_flags(&self.address_align, address, ty),
                )
            })
            .collect()
    }

    pub(super) fn offset(&mut self, pointer: Value, offset: u64) -> Value {
        if offset == 0 {
            return pointer;
        }
        let displacement = self.b.ins().iconst(Type::I64, offset as i64);
        let result = self.b.ins().ptradd(pointer, displacement);
        if let Some(&align) = self.address_align.get(&pointer) {
            self.address_align
                .insert(result, align.min(1u64 << offset.trailing_zeros()));
        }
        result
    }

    /// Where code at `offset` in the body's file is, for a
    /// `#[track_caller]` callee: where the function was called from if
    /// it takes that, as rustc passes it on.
    pub(super) fn location_here(&mut self, offset: u32) -> Value {
        if let Some(location) = self.caller_location {
            return location;
        }
        let name = self.ctx.location(self.file, offset);
        let data = self.b.import_data(&name);
        self.b.ins().symbol_addr(keel_ir::Symbol::Data(data))
    }

    pub(super) fn pointer_callee(&mut self, function: FunctionId, args: GenericArgs) -> FuncRef {
        let instance = self.ctx.resolve_instance(Instance { function, args });
        if self.ctx.has_pointer_wrapper(instance) {
            let sig = self.ctx.normalized_signature(instance);
            let sig = self.ctx.instance_signature(instance, &sig, true);
            self.b
                .import_function(&self.ctx.pointer_symbol(instance), sig)
        } else {
            self.callee(function, args)
        }
    }

    pub(super) fn callee(&mut self, func: FunctionId, generic_args: GenericArgs) -> FuncRef {
        let instance = Instance {
            function: func,
            args: generic_args,
        };
        let instance = self.ctx.resolve_instance(instance);
        if let Some(&callee) = self.callees.get(&instance) {
            return callee;
        }
        let sig = self.ctx.normalized_signature(instance);
        let stride = self.ctx.last_and_unwrap.and_then(|(last, _)| {
            if instance.function != last {
                return None;
            }
            let [param] = &*sig.params else { return None };
            let TyKind::Ref(_, slice) = param.kind() else {
                return None;
            };
            let TyKind::Slice(element) = slice.kind() else {
                return None;
            };
            let layout = self.ctx.layouts.of(element);
            layout.exact.then_some(layout.size)
        });
        let function = &self.ctx.hir.items.functions[instance.function];
        let mut sig = self.ctx.convention(instance).signature(
            self.sigs,
            &self.ctx.layouts,
            &sig,
            function.is_variadic,
            self.ctx.target,
        );
        if self.ctx.takes_location(instance) {
            sig.params.push(AbiParam::new(Type::Ptr));
        }
        let symbol = instance_symbol(self.ctx.hir, self.ctx.symbols, instance);
        if function.is_extern
            && function.abi.is_c()
            && let Some(canonical) = self.ctx.external_signatures.get(&symbol)
        {
            sig = canonical.clone();
        }
        if inline_body_requested(&self.ctx.hir.items, instance)
            && let Some(refs) = &mut self.ctx.inline_refs
        {
            refs.entry(symbol.clone()).or_insert(instance);
        }
        if let Some(stride) = stride {
            self.ctx.call_hints.last.insert(symbol.clone(), stride);
        } else if self
            .ctx
            .last_and_unwrap
            .is_some_and(|(_, unwrap)| instance.function == unwrap)
            && sig.returns.as_slice() == [AbiParam::new(Type::Ptr)]
        {
            self.ctx.call_hints.unwrap.insert(symbol.clone());
        }
        let callee = self.b.import_function(&symbol, sig);
        self.callees.insert(instance, callee);
        callee
    }

    /// A call of trait method `func` on a trait object: the method is
    /// the vtable's, called through a pointer with C's convention. The
    /// receiver (`&self`, `Box<Self, A>`, `Rc<Self>`, `Pin<&mut Self>`...)
    /// carries the object's vtable alongside its data pointer and any
    /// additional fields (such as a custom allocator `A`); removing only
    /// the vtable leaf leaves the exact receiver leaves the concrete
    /// method expects.
    pub(super) fn virtual_call(
        &mut self,
        func: FunctionId,
        generic_args: GenericArgs,
        args: &[flux_mir::Operand],
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
    ) {
        let items = &self.ctx.hir.items;
        let sigs = &self.ctx.typed.sigs;
        let index = flux_mir::vtable::method_index(items, sigs, func, generic_args)
            .expect("a trait object's method has a slot");
        let sig = flux_solve::traits::instance_sig(items, sigs, func, generic_args);
        let receiver = self.operand(&args[0]);
        let receiver_ty = self.body.operand_ty(&args[0], self.sigs);
        let (vtable_index, thin_types) = split_vtable_receiver(self.sigs, receiver_ty)
            .expect("an object receiver has a vtable leaf");
        let vtable = receiver[vtable_index];
        // The receiver's leaves without the vtable, preserving each remaining
        // leaf's concrete type (e.g. a custom Box allocator's scalar fields).
        let mut params = sig.params.to_vec();
        params[0] = Ty::tuple(&thin_types);
        let thin = FnSig {
            params: params.into(),
            ret: sig.ret,
        };
        let sig_ref = self.b.import_signature(signature(
            self.sigs,
            &self.ctx.layouts,
            &thin,
            false,
            self.ctx.target,
        ));
        let address = self.offset(vtable, 8 * index as u64);
        let pointer = self.b.ins().load_with_flags(
            Type::Ptr,
            address,
            address_flags(&self.address_align, address, Type::Ptr),
        );
        let mut leaves: Values = receiver
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| (i != vtable_index).then_some(v))
            .collect();
        for arg in &args[1..] {
            leaves.extend(self.rust_argument(arg));
        }
        let (&first, rest) = leaves.split_first().expect("a receiver address");
        let rest: Values = rest.iter().copied().collect();
        self.call_values(
            sig.ret,
            first,
            rest,
            dest,
            target,
            Call::Indirect {
                sig: sig_ref,
                pointer,
            },
        );
    }

    pub(super) fn align_up_dynamic(&mut self, size: Value, align: Value) -> Value {
        let one = self.b.ins().iconst(Type::I64, 1);
        let mask = self.b.ins().isub(align, one);
        let padded = self.b.ins().iadd(size, mask);
        let inverse = self.b.ins().bnot(mask);
        self.b.ins().and(padded, inverse)
    }

    pub(super) fn effective_tail_align(&mut self, align: Value, pack: Option<u64>) -> Value {
        if let Some(pack) = pack {
            let cap = self.b.ins().iconst(Type::I64, pack as i64);
            let above = self.b.ins().icmp(IntCC::Ugt, align, cap);
            self.b.ins().select(above, cap, align)
        } else {
            align
        }
    }

    /// Vtables describe the terminal concrete type; enclosing DST prefixes
    /// contribute their own padding and alignment without moving the base.
    pub(super) fn vtable_layout_values(
        &mut self,
        vtable: Value,
        layers: &[flux_mir::layout::VTableLayer],
    ) -> (Value, Value) {
        let size_at = self.offset(vtable, 8);
        let mut size = self
            .b
            .ins()
            .load_with_flags(Type::I64, size_at, aligned(Type::I64));
        let align_at = self.offset(vtable, 16);
        let mut align = self
            .b
            .ins()
            .load_with_flags(Type::I64, align_at, aligned(Type::I64));
        for layer in layers.iter().rev() {
            let tail_align = self.effective_tail_align(align, layer.pack);
            let prefix = self.b.ins().iconst(Type::I64, layer.prefix_size as i64);
            let offset = self.align_up_dynamic(prefix, tail_align);
            let prefix_align = self.b.ins().iconst(Type::I64, layer.prefix_align as i64);
            let larger = self.b.ins().icmp(IntCC::Ugt, tail_align, prefix_align);
            align = self.b.ins().select(larger, tail_align, prefix_align);
            let end = self.b.ins().iadd(offset, size);
            size = self.align_up_dynamic(end, align);
        }
        (size, align)
    }

    pub(super) fn vtable_field_offset(
        &mut self,
        ty: Ty,
        field: u32,
        vtable: Value,
    ) -> Option<Value> {
        let layout = self.ctx.layouts.vtable_layout(ty)?;
        let layer = layout.layers.first()?;
        if layer.tail_field != field {
            return None;
        }
        let (_, align) = self.vtable_layout_values(vtable, &layout.layers[1..]);
        let align = self.effective_tail_align(align, layer.pack);
        let prefix = self.b.ins().iconst(Type::I64, layer.prefix_size as i64);
        Some(self.align_up_dynamic(prefix, align))
    }

    /// `size_of_val`, `align_of_val` or `drop_in_place` of a trait
    /// object, which `mono` leaves to code generation: the vtable's
    /// size or alignment word, or a call of its drop function, if it has
    /// one, with the data pointer.
    pub(super) fn dyn_intrinsic(
        &mut self,
        func: FunctionId,
        args: &[Operand],
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
    ) {
        let name = self.ctx.hir.items.functions[func].name;
        let leaves = self.operand(&args[0]);
        let (data, vtable) = (leaves[0], leaves[1]);
        let word = |this: &mut Self, index: u64, ty: Type| {
            let at = this.offset(vtable, 8 * index);
            this.b.ins().load_with_flags(ty, at, aligned(ty))
        };
        match name.as_str() {
            "size_of_val" => {
                let pointee = pointee_of(self.body.operand_ty(&args[0], self.sigs))
                    .expect("size_of_val pointer");
                let layers = self
                    .ctx
                    .layouts
                    .vtable_layout(pointee)
                    .expect("validated dynamic layout");
                let (size, _) = self.vtable_layout_values(vtable, &layers.layers);
                self.write(dest, &[size]);
            }
            "align_of_val" => {
                let pointee = pointee_of(self.body.operand_ty(&args[0], self.sigs))
                    .expect("align_of_val pointer");
                let layers = self
                    .ctx
                    .layouts
                    .vtable_layout(pointee)
                    .expect("validated dynamic layout");
                let (_, align) = self.vtable_layout_values(vtable, &layers.layers);
                self.write(dest, &[align]);
            }
            _ => {
                // A null slot: nothing to drop.
                let drop = word(self, 0, Type::Ptr);
                let address = self
                    .b
                    .ins()
                    .convert(keel_ir::ConvertOp::PtrToInt, Type::I64, drop);
                let zero = self.b.ins().iconst(Type::I64, 0);
                let null = self.b.ins().icmp(IntCC::Eq, address, zero);
                let call = self.b.create_block();
                let done = self.b.create_block();
                self.b.ins().brif(null, done, &[], call, &[]);
                self.b.switch_to_block(call);
                let sig = Signature::new(&[Type::Ptr], &[]);
                let sig_ref = self.b.import_signature(sig);
                self.emit_call(
                    Call::Indirect {
                        sig: sig_ref,
                        pointer: drop,
                    },
                    &[data],
                );
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(done);
            }
        }
        match target {
            Some(target) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            None => {
                self.b.ins().trap();
            }
        }
    }

    pub(super) fn panic_block(&mut self) -> Block {
        if let Some(block) = self.panic_block {
            return block;
        }
        self.ctx.uses_abort = true;
        let block = self.b.create_block();
        self.panic_block = Some(block);
        block
    }
}
