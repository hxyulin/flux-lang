//! Expression, statement, operator, and assignment lowering.

use super::*;

impl Builder<'_> {
    /// Coercing a `*mut` pointer to a `*const` one keeps its pointee's
    /// lifetimes, which a cast written with `as` may change.
    pub(super) fn relate_pointer_coercion(
        &mut self,
        source: Local,
        dest: &Place,
        range: TextRange,
    ) {
        if let TyKind::RawPtr(_, pointee) = self.locals[source].ty.kind()
            && let TyKind::RawPtr(_, target) = self.place_ty(dest).kind()
            && pointee == target
        {
            let covariant = flux_ty::regions::Variance::Covariant;
            self.region_relations
                .push((source.into(), dest.clone(), covariant, range));
        }
    }

    /// Evaluates `expr` and stores its value in `dest`, reborrowing it if
    /// type checking said so.
    pub(super) fn lower_into(&mut self, expr: ExprId, dest: &Place) {
        if self.own_ty(expr) == Ty::NEVER && self.types.never_coercions.get(expr).is_some() {
            // Evaluate the diverging expression with its own type. Its caller
            // uses a destination of the coerced type only on unreachable paths.
            let never = self.temp(Ty::NEVER);
            self.lower_value(expr, &never.into());
            return;
        }
        // A binder/free-region coercion of a pointer is represented even
        // though both signatures have the same machine pointer layout.
        if self.types.reified.get(expr).is_some()
            && matches!(self.own_ty(expr).kind(), TyKind::FnPtr(_))
            && self.own_ty(expr) != self.place_ty(dest)
        {
            let source = self.temp(self.own_ty(expr));
            self.lower_value(expr, &source.into());
            let value = self.read(source.into());
            self.assign(
                dest,
                Rvalue::Cast(value, self.place_ty(dest)),
                self.range(expr),
            );
            return;
        }
        // A function item coerced to a pointer: the item is evaluated,
        // for what its expression does, then its address taken.
        if self.types.reified.get(expr).is_some()
            && let TyKind::FnDef(def) = self.own_ty(expr).kind()
        {
            let item = self.temp(self.own_ty(expr));
            self.lower_value(expr, &item.into());
            let ty = self.place_ty(dest);
            let pointer = self.reify_item(expr, def, ty, Some(item));
            self.assign(dest, Rvalue::Use(pointer), self.range(expr));
            return;
        }
        // A closure that captures nothing coerced to a pointer: to its
        // `call_once`, which takes nothing for it.
        if self.types.reified.get(expr).is_some()
            && let Some(instance) = self.closure_pointer(self.own_ty(expr))
        {
            let closure = self.own_ty(expr);
            let item = self.temp(closure);
            self.lower_value(expr, &item.into());
            let ty = self.place_ty(dest);
            let pointer = Constant::Fn {
                function: instance.function,
                args: instance.args,
                ty,
            };
            self.assign(dest, Rvalue::Use(Operand::Const(pointer)), self.range(expr));
            return;
        }
        // A reference to an array as one to a slice: the reference, then
        // its unsizing; a reference as a raw pointer, the same.
        if let Some(&ty) = self.types.unsizes.get(expr) {
            if let Some((from_pointer, pointer)) =
                flux_solve::pin_pointer(self.items, self.expr_ty(expr))
                    .zip(flux_solve::pin_pointer(self.items, ty))
                && let TyKind::Adt(pin, _) = ty.kind()
            {
                // Move only the pointer wrapper. The pinned payload stays at
                // its address, and the ordinary inner unsize checks its regions.
                let source = self.temp(self.expr_ty(expr));
                self.lower_value(expr, &source.into());
                let place = Place::from(source).field(0);
                let value = if let (
                    TyKind::Ref(Mutability::Mut, pointee),
                    TyKind::Ref(Mutability::Not, _),
                ) = (from_pointer.kind(), pointer.kind())
                {
                    let reference = self.temp(Ty::new(TyKind::Ref(Mutability::Not, pointee)));
                    self.assign(
                        &reference.into(),
                        Rvalue::Ref {
                            raw: false,
                            mutability: Mutability::Not,
                            place: place.deref_of(from_pointer),
                            two_phase: false,
                        },
                        self.range(expr),
                    );
                    self.read(reference.into())
                } else {
                    self.read(place)
                };
                let target = self.temp(pointer);
                self.assign(
                    &target.into(),
                    Rvalue::Unsize(value, pointer),
                    self.range(expr),
                );
                let value = self.read(target.into());
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(pin.strukt), vec![value]),
                    self.range(expr),
                );
                return;
            }
            let reference = match self.types.reborrows.get(expr) {
                Some(&m) => {
                    let pointee = match self.expr_ty(expr).kind() {
                        TyKind::Ref(_, pointee) => pointee,
                        _ => Ty::ERROR,
                    };
                    Ty::new(TyKind::Ref(m, pointee))
                }
                None => self.expr_ty(expr),
            };
            let temp = self.temp(reference);
            self.lower_reborrowed(expr, &temp.into());
            let mut operand = self.read(temp.into());
            let to_object =
                matches!(ty.kind(), TyKind::Ref(_, p) | TyKind::RawPtr(_, p) if p.is_dyn());
            let pointee = |ty: Ty| match ty.kind() {
                TyKind::Ref(_, p) | TyKind::RawPtr(_, p) => Some(p),
                _ => None,
            };
            let structural = pointee(reference)
                .zip(pointee(ty))
                .is_some_and(|(a, b)| flux_solve::array_unsize(&self.typed.sigs, a, b).is_some());
            // Normalize pointer kind and mutability before adding metadata.
            if let TyKind::RawPtr(m, _) = ty.kind()
                && (to_object || structural)
                && let Some(pointee) = pointee(reference)
            {
                let raw_ty = Ty::raw_ptr(m, pointee);
                if reference != raw_ty {
                    let raw = self.temp(raw_ty);
                    self.assign(&raw.into(), Rvalue::Cast(operand, raw_ty), self.range(expr));
                    self.relate_pointer_coercion(temp, &raw.into(), self.range(expr));
                    operand = self.read(raw.into());
                }
            }
            let rvalue = if let TyKind::RawPtr(..) = ty.kind()
                && !to_object
                && !structural
            {
                self.relate_pointer_coercion(temp, dest, self.range(expr));
                Rvalue::Cast(operand, ty)
            } else {
                Rvalue::Unsize(operand, ty)
            };
            // At the value a block ends with, where rustc reports what
            // the coercion needs.
            let mut at = expr;
            while let Expr::Block {
                tail: Some(tail), ..
            } = self.body.exprs[at]
            {
                at = tail;
            }
            self.assign(dest, rvalue, self.range(at));
            return;
        }
        self.lower_reborrowed(expr, dest);
    }

    /// Late outputs use a tied register conservatively. Seed that register
    /// without reading the possibly uninitialized output place.
    pub(super) fn asm_output_seed(&mut self, ty: Ty, range: TextRange) -> Operand {
        let value = match ty.kind() {
            TyKind::Int(int) => return Operand::Const(Constant::int(0, int)),
            TyKind::Float(float) => return Operand::Const(Constant::Float { bits: 0, ty: float }),
            TyKind::RawPtr(..) => Rvalue::Cast(Operand::Const(Constant::int(0, IntTy::Usize)), ty),
            TyKind::Array(elem, length) => {
                let zero = self.asm_output_seed(elem, range);
                Rvalue::Repeat(zero, length)
            }
            TyKind::Adt(adt, _) => {
                let fields = flux_solve::fields(&self.typed.sigs, ty).unwrap_or_default();
                let values = fields
                    .iter()
                    .map(|&ty| self.asm_output_seed(ty, range))
                    .collect();
                Rvalue::Aggregate(AggregateKind::Struct(adt.strukt), values)
            }
            _ => unreachable!("checked assembly output type"),
        };
        let local = self.temp(ty);
        self.assign(&local.into(), value, range);
        self.read(local.into())
    }

    /// Whether `ty` is a number, `bool` or `char`.
    pub(super) fn is_scalar(&self, ty: Ty) -> bool {
        ty.scalar_int().is_some() || ty.as_float().is_some() || ty == Ty::BOOL
    }

    /// Evaluates `expr` and stores its value in `dest`, reborrowing it if
    /// type checking said so.
    pub(super) fn lower_reborrowed(&mut self, expr: ExprId, dest: &Place) {
        let Some(&mutability) = self.types.reborrows.get(expr) else {
            return self.lower_value(expr, dest);
        };
        // `&**r` for a deref coercion.
        let derefs = self.types.deref_coercions.get(expr).copied().unwrap_or(1);
        let overloads = self
            .types
            .coercion_derefs
            .get(expr)
            .cloned()
            .unwrap_or_default();
        // A projection can be borrowed directly even when its base needs a
        // temporary. Reading the projection first would move the reference
        // out of that temporary, which is illegal for an indexed array.
        let place = if is_place(self.body, self.types, expr)
            || matches!(
                self.body.exprs[expr],
                Expr::Field { .. } | Expr::Index { .. }
            ) {
            self.lower_place_deref(expr, derefs, &overloads)
        } else {
            let temp = self.temp(self.expr_ty(expr));
            self.lower_value(expr, &temp.into());
            let range = self.range(expr);
            let mut place = Place::from(temp);
            for step in 0..derefs {
                place = match overloads.iter().find(|o| o.step == step) {
                    Some(o) => self.overloaded_deref(place, *o, range),
                    None => {
                        let ty = self.place_ty(&place);
                        place.deref_of(ty)
                    }
                };
            }
            place
        };
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: mutability == Mutability::Mut
                && self.call_arguments.contains(&expr)
                && !matches!(self.body.exprs[expr], Expr::Ref { mutable: true, .. }),
        };
        // A block's is its value's, where rustc reports it.
        let mut at = expr;
        while let Expr::Block {
            tail: Some(tail), ..
        } = self.body.exprs[at]
        {
            at = tail;
        }
        self.assign(dest, rvalue, self.range(at));
    }

    /// Evaluates `expr` and stores its value in `dest`.
    pub(super) fn lower_value(&mut self, expr: ExprId, dest: &Place) {
        self.value_depth += 1;
        match self.types.expr_regions.get(expr) {
            Some(regions) => self.lower_annotated(expr, regions, dest),
            None => self.lower_value_as_is(expr, dest),
        }
        self.value_depth -= 1;
    }

    /// A constructor whose path writes lifetimes, `S::<'a> { .. }`: built
    /// in a temporary whose type is exactly the written one, as rustc's
    /// user type annotation has it, then moved into `dest`, which may
    /// be a subtype.
    pub(super) fn lower_annotated(
        &mut self,
        expr: ExprId,
        regions: &[flux_ty::regions::Region],
        dest: &Place,
    ) {
        let range = self.range(expr);
        if self.const_closure.is_some()
            && regions
                .iter()
                .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
        {
            self.errors.push(flux_hir::Diagnostic::new(
                range,
                "named lifetime arguments in constant closures are not supported yet",
            ));
            return self.lower_value_as_is(expr, dest);
        }
        let ty = self.own_ty(expr);
        let value = self.temp(ty);
        self.lower_value_as_is(expr, &value.into());
        let annotation = self.locals.alloc(LocalDecl {
            ty,
            kind: LocalKind::Temp,
        });
        self.region_annotations
            .push((annotation, regions.into(), range));
        self.region_relations.push((
            value.into(),
            annotation.into(),
            flux_ty::regions::Variance::Invariant,
            range,
        ));
        let value = self.read(value.into());
        self.assign(dest, Rvalue::Use(value), range);
    }

    pub(super) fn lower_value_as_is(&mut self, expr: ExprId, dest: &Place) {
        let range = self.range(expr);
        if let Some(rows) = self.types.const_arg_regions.get(expr) {
            if let Some(konst) = self.const_closure {
                let names = self.items.consts[konst]
                    .owner
                    .and_then(flux_hir::Owner::as_impl)
                    .and_then(|owner| self.typed.sigs.regions.impls.get(owner))
                    .map_or(0, |regions| regions.names.len());
                if rows.iter().any(|(_, row)| {
                    row.iter().any(|region| {
                        matches!(region, flux_ty::regions::Region::Param(index) if *index as usize >= names)
                    })
                }) {
                    self.errors.push(flux_hir::Diagnostic::new(
                        range,
                        "named lifetime arguments in constant closures are not supported yet",
                    ));
                }
            }
            let instance = self.types.consts[expr];
            let ty = self.own_ty(expr);
            let local = self.temp(ty);
            self.operand_type_args.insert(local, rows.clone());
            self.assign(
                &local.into(),
                Rvalue::Use(Operand::Const(Constant::Item {
                    id: instance.konst,
                    args: instance.args,
                    ty,
                })),
                range,
            );
            let operand = self.read(local.into());
            self.assign(dest, Rvalue::Use(operand), range);
            return;
        }
        let body = self.body;
        match &body.exprs[expr] {
            Expr::Pin(inner) => {
                self.extending = self.extended_refs.contains(&expr);
                let place = self.lower_place(*inner);
                self.extending = false;
                let reference =
                    self.temp(Ty::new(TyKind::Ref(Mutability::Mut, self.place_ty(&place))));
                self.assign(
                    &reference.into(),
                    Rvalue::Ref {
                        raw: false,
                        mutability: Mutability::Mut,
                        place,
                        two_phase: false,
                    },
                    range,
                );
                let pointer = self.read(reference.into());
                let TyKind::Adt(pin, _) = self.own_ty(expr).kind() else {
                    return;
                };
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(pin.strukt), vec![pointer]),
                    range,
                );
            }
            Expr::OffsetOf { .. } => {
                if let Some((ty, fields)) = self.types.offsets.get(expr) {
                    self.assign(dest, Rvalue::OffsetOf(*ty, fields.clone()), range);
                }
            }
            Expr::InlineAsm(asm) => {
                let mut places = Vec::new();
                let mut inputs = Vec::new();
                let mut tys = Vec::new();
                for (index, (&operand, register)) in body.lists[asm.operands]
                    .iter()
                    .zip(asm.registers.iter())
                    .enumerate()
                {
                    if register.input_only() {
                        let input = match register {
                            flux_hir::AsmRegister::Const if asm.options.naked => {
                                let Item::Function(function, _) = self.item else {
                                    unreachable!("naked assembly is in a function body");
                                };
                                let parameters = crate::inline_consts::parameters(
                                    self.items,
                                    ClosureOwner::Function(function),
                                );
                                self.register_inline_constant(operand, parameters)
                                    .unwrap_or_else(|| self.lower_operand(operand))
                            }
                            flux_hir::AsmRegister::Const => self
                                .closed_inline_constant(operand)
                                .unwrap_or_else(|| self.lower_operand(operand)),
                            flux_hir::AsmRegister::Sym => {
                                let ty = self.own_ty(operand);
                                Operand::Const(match (&body.exprs[operand], ty.kind()) {
                                    (Expr::Path(Res::Static(id)), _) => Constant::Static {
                                        id: *id,
                                        ty: Ty::raw_ptr(Mutability::Not, ty),
                                    },
                                    (_, TyKind::FnDef(def)) => Constant::Fn {
                                        function: def.function,
                                        args: def.args,
                                        ty: Ty::new(TyKind::FnPtr(def.sig)),
                                    },
                                    _ => unreachable!("naked assembly symbols were type checked"),
                                })
                            }
                            _ => self.lower_operand(operand),
                        };
                        if *register == flux_hir::AsmRegister::Const
                            && !matches!(
                                input,
                                Operand::Const(
                                    Constant::Int { .. }
                                        | Constant::Item { .. }
                                        | Constant::Inline { .. }
                                        | Constant::TyConst { .. }
                                )
                            )
                        {
                            self.errors.push(flux_hir::Diagnostic::new(
                                self.range(operand),
                                "expected an integer constant for assembly operand",
                            ));
                        }
                        inputs.push(input);
                        continue;
                    }
                    let output = asm
                        .outputs
                        .iter()
                        .find(|(i, _)| *i as usize == index)
                        .map(|(_, expr)| *expr);
                    let separate_input = output.filter(|_| !register.output_only()).map(|_| {
                        let input = self.lower_operand(operand);
                        let snapshot = self.temp(self.own_ty(operand));
                        // Output-place evaluation may change the input's source.
                        self.assign(&snapshot.into(), Rvalue::Use(input), range);
                        self.read(snapshot.into())
                    });
                    let place = match output {
                        Some(None) => self.temp(self.own_ty(operand)).into(),
                        Some(Some(output)) => self.lower_place(output),
                        None => self.lower_place(operand),
                    };
                    let ty = self.place_ty(&place);
                    let snapshot = self.temp(ty);
                    let input = if register.output_only() {
                        self.asm_output_seed(ty, range)
                    } else {
                        if let Some(input) = separate_input {
                            input
                        } else {
                            Operand::Copy(place.clone())
                        }
                    };
                    self.assign(&snapshot.into(), Rvalue::Use(input), range);
                    places.push(place);
                    inputs.push(self.read(snapshot.into()));
                    tys.push(ty);
                }
                let result = self.temp(Ty::tuple(&tys));
                self.assign(
                    &result.into(),
                    Rvalue::InlineAsm {
                        template: asm.template.clone(),
                        registers: asm.registers.clone(),
                        options: asm.options,
                        inputs,
                    },
                    range,
                );
                for (i, place) in places.iter().enumerate() {
                    let value = Place::from(result).field(i as u32);
                    self.assign(place, Rvalue::Use(self.read(value)), range);
                }
                if asm.options.noreturn {
                    self.terminate(TerminatorKind::Unreachable, range);
                } else {
                    self.assign_unit(dest, range);
                }
            }
            Expr::Path(Res::Const(_) | Res::ConstParam(_)) => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Path(Res::Assoc { .. }) if self.types.associated_variants.get(expr).is_some() => {
                let &(strukt, variant) = &self.types.associated_variants[expr];
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), Vec::new()),
                    range,
                );
            }
            Expr::Path(Res::Assoc { .. }) if self.types.consts.get(expr).is_some() => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            // A function item has no value but its type, a tuple
            // struct's or variant's constructor too.
            Expr::Path(
                Res::Function(_) | Res::Assoc { .. } | Res::Struct(_) | Res::Variant(..),
            ) if matches!(self.own_ty(expr).kind(), TyKind::FnDef(_)) => {
                let item = Constant::FnItem(self.own_ty(expr));
                self.assign(dest, Rvalue::Use(Operand::Const(item)), range);
            }
            Expr::Missing | Expr::Path(Res::Function(_) | Res::Assoc { .. } | Res::Err) => {
                self.bug("a missing or unresolved expression", range);
            }
            Expr::Literal(_) => {
                let operand = self.direct_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Tuple(fields) => {
                let operands = self.body.lists[*fields]
                    .iter()
                    .map(|&f| self.lower_operand(f))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Tuple, operands),
                    range,
                );
            }
            Expr::Path(Res::Struct(strukt)) => {
                // Only unit structs type-check as values.
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Struct(*strukt), Vec::new()),
                    range,
                );
            }
            Expr::Path(Res::Variant(strukt, variant)) => {
                // Only unit variants type-check as values.
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(*strukt, *variant), Vec::new()),
                    range,
                );
            }
            Expr::Let { .. } => {
                // Only in conditions, which lower them as branches.
                self.bug("`let` outside a condition", range);
            }
            Expr::Match { scrutinee, arms } => {
                self.lower_match(*scrutinee, &self.body.lists[*arms], dest, range);
            }
            Expr::Closure { .. } => self.lower_closure(expr, dest, range),
            Expr::Path(Res::Local(binding))
                if self.binding_locals.get(*binding).is_none()
                    && self.guard_places.get(*binding).is_none()
                    && self.upvar_place(expr).is_none() =>
            {
                self.bug("a local neither declared nor captured", range);
            }
            // Reads of places, including fields of values that are not
            // places: `make().x`.
            Expr::Path(Res::Local(_) | Res::Static(_))
            | Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnaryOp::Deref, ..
            } => {
                let place = self.lower_place(expr);
                let mut operand = self.read(place);
                if let Operand::Move(ref moved) = operand
                    && let Some(binding) = self.guard_move_binding(expr, moved)
                {
                    let name = body.bindings[binding].name;
                    self.errors.push(flux_hir::Diagnostic::new(
                        range,
                        format!("cannot move out of `{name}` in pattern guard"),
                    ));
                    // Moves nothing, as in rustc, so later uses are not errors
                    // too; the program does not compile.
                    operand = Operand::Copy(moved.clone());
                }
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Ref {
                mutable,
                expr: inner,
            } => {
                // Only a literal empty array may be mutably promoted here.
                // It has no elements to mutate or drop, even for generic T
                // or T: Drop. Other zero-sized values (including [(); 1])
                // still need ordinary exclusive loans and local storage.
                let promoted = if *mutable {
                    match &body.exprs[*inner] {
                        Expr::Array(fields) if body.lists[*fields].is_empty() => {
                            Some(crate::eval::Value::Aggregate(Default::default()))
                        }
                        _ => None,
                    }
                } else if self
                    .promotable_const_projection(body, self.types, *inner, &mut Vec::new())
                    .is_some()
                {
                    // The place path below preserves a named constant's
                    // whole allocation. Promoting only its field value here
                    // would discard the root's alignment and field offset.
                    None
                } else {
                    self.promotable(*inner)
                };
                // A promoted value lives forever, as rustc's does.
                if let Some(value) = promoted {
                    self.check_promoted_functions(*inner);
                    let index = self.promoted.len() as u32;
                    self.promoted.push(value);
                    let ty = self.own_ty(expr);
                    let constant = Constant::Promoted { index, ty };
                    self.assign(dest, Rvalue::Use(Operand::Const(constant)), range);
                    return;
                }
                // Inline constants and aggregate fields can require
                // evaluation in this instance before promotion.
                if !*mutable
                    && !self.const_initializer
                    && (body.const_blocks.get(*inner).is_some()
                        || matches!(
                            body.exprs[*inner],
                            Expr::Array(_)
                                | Expr::Repeat { .. }
                                | Expr::Record { .. }
                                | Expr::Tuple(_)
                                | Expr::Call { .. }
                                | Expr::Binary { .. }
                                | Expr::Unary { .. }
                                | Expr::Cast { .. }
                                | Expr::Block { .. }
                                | Expr::Path(Res::ConstParam(_))
                        ))
                    && self.const_temporary(*inner, false)
                    && let Some(constant) =
                        self.register_inline_constant(expr, self.inline_parameters())
                {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                // A record of already promotable values can still require
                // per-instance evaluation for function and constant addresses.
                if !*mutable
                    && !self.const_initializer
                    && let Item::Function(function, _) = self.item
                    && let Expr::Record { fields, spread: None, .. } = body.exprs[*inner]
                    && let parameters = crate::inline_consts::parameters(
                        self.items,
                        ClosureOwner::Function(function),
                    )
                    && parameters != 0
                    && !self.needs_drop(self.own_ty(*inner))
                    && body.lists[fields].iter().all(|&(_, field)| {
                        self.promotable(field).is_some()
                            || match body.exprs[field] {
                                Expr::Ref { mutable: false, expr } => {
                                    matches!(body.exprs[expr], Expr::Path(res) if self.const_of(expr, res).is_some())
                                        && self.const_temporary(expr, false)
                                }
                                Expr::Path(res) => (self.types.reified.get(field).is_some()
                                    && matches!(self.own_ty(field).kind(), TyKind::FnDef(_)))
                                    || (self.const_of(field, res).is_some()
                                        && self.const_temporary(field, false)),
                                _ => false,
                            }
                    })
                    && let Some(constant) = self.register_inline_constant(expr, parameters)
                {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                let promoted_place = if !*mutable {
                    self.promoted_const_place(*inner)
                } else {
                    None
                };
                let retain = self.const_initializer
                    && !*mutable
                    && promoted_place.is_none()
                    && self.const_temporary(*inner, true);
                let saved_extension = self.extend_at;
                if retain {
                    self.extend_at = Some((usize::MAX, 0));
                }
                self.extending = retain || self.extended_refs.contains(&expr);
                let place = promoted_place.unwrap_or_else(|| self.lower_place(*inner));
                self.extending = false;
                if retain {
                    self.extend_at = saved_extension;
                }
                let mutability = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let rvalue = Rvalue::Ref {
                    raw: false,
                    mutability,
                    place,
                    two_phase: false,
                };
                self.assign(dest, rvalue, range);
            }
            // A reference, at once cast to a raw pointer: the place is
            // accessed as a borrow of it is, but no loan outlives it.
            Expr::RawRef {
                mutable,
                expr: inner,
            } => {
                let mutability = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let place = self.lower_place(*inner);
                self.assign(
                    dest,
                    Rvalue::Ref {
                        raw: true,
                        mutability,
                        place,
                        two_phase: false,
                    },
                    range,
                );
            }
            Expr::Record {
                target,
                fields,
                spread,
            } => {
                let (strukt, variant) = record_variant(*target, self.own_ty(expr))
                    .expect("type checking resolved the record constructor");
                self.lower_record(
                    strukt,
                    variant,
                    &self.body.lists[*fields],
                    *spread,
                    dest,
                    range,
                );
            }
            Expr::Array(elements) => {
                let elem = match self.expr_ty(expr).kind() {
                    TyKind::Array(elem, _) => elem,
                    _ => Ty::ERROR,
                };
                let operands = self.body.lists[*elements]
                    .iter()
                    .map(|&e| self.lower_operand(e))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Array(elem), operands),
                    range,
                );
            }
            Expr::Repeat { value, .. } => {
                let (elem, count) = match self.expr_ty(expr).kind() {
                    TyKind::Array(elem, count) => (elem, count),
                    _ => (Ty::ERROR, Ty::usize_value(0)),
                };
                let operand = self.lower_operand(*value);
                if count.as_usize() == Some(0)
                    && !self.body.repeat_const_operand(*value)
                    && self.needs_drop(elem)
                {
                    // A non-constant operand is evaluated once even for an
                    // empty array. Its value has no element to own it.
                    let temp = self.temp(elem);
                    self.assign(&temp.into(), Rvalue::Use(operand), range);
                    self.drop_place(temp.into(), range);
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Array(elem), Vec::new()),
                        range,
                    );
                } else {
                    self.assign(dest, Rvalue::Repeat(operand, count), range);
                }
            }
            Expr::Block { stmts, tail, .. } => {
                if let Some(constant) = self.closed_inline_constant(expr) {
                    self.assign(dest, Rvalue::Use(constant), range);
                    return;
                }
                self.scoped(ScopeKind::Block, range, |b| {
                    for stmt in self.body.lists[*stmts].iter() {
                        b.scoped(ScopeKind::Temps, range, |b| {
                            b.value_depth = 1;
                            b.lower_stmt(stmt);
                        });
                    }
                    match tail {
                        Some(tail) => {
                            if matches!(
                                b.source_map.editions.get(expr),
                                Some(
                                    flux_syntax::Edition::E2015
                                        | flux_syntax::Edition::E2018
                                        | flux_syntax::Edition::E2021
                                )
                            ) {
                                let target = b.scopes[..b.scopes.len() - 1]
                                    .iter()
                                    .rposition(|s| s.kind == ScopeKind::Temps)
                                    .unwrap_or(0);
                                let saved =
                                    b.temporary_scope_override.replace((b.scopes.len(), target));
                                b.lower_into(*tail, dest);
                                b.temporary_scope_override = saved;
                            } else {
                                b.scoped(ScopeKind::Temps, range, |b| b.lower_into(*tail, dest));
                            }
                        }
                        None => b.assign_unit(dest, range),
                    }
                });
                // An inline constant's value cannot borrow its evaluation
                // frame, even if nothing uses the value.
                if self.body.const_blocks.get(expr).is_some()
                    && let Some(block) = self.current
                {
                    self.blocks[block.index()].0.push(Statement {
                        kind: StatementKind::PlaceMention(dest.clone()),
                        range,
                    });
                }
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } if self.has_let(*condition) => {
                self.lower_if_let(
                    *condition,
                    *then_branch,
                    *else_branch,
                    dest,
                    range,
                    matches!(
                        self.source_map.editions.get(expr),
                        Some(
                            flux_syntax::Edition::E2015
                                | flux_syntax::Edition::E2018
                                | flux_syntax::Edition::E2021
                        )
                    ),
                );
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                if let Some(enabled) = self.panic_strategy_condition(*condition) {
                    if enabled {
                        self.lower_into(*then_branch, dest);
                    } else if let Some(branch) = else_branch {
                        self.lower_into(*branch, dest);
                    } else {
                        self.assign_unit(dest, range);
                    }
                    return;
                }
                let cond = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(*condition));
                let then_block = self.new_block();
                let else_block = self.new_block();
                let join = self.new_block();
                self.terminate(
                    TerminatorKind::SwitchInt {
                        discr: cond,
                        targets: vec![(0, else_block)],
                        otherwise: then_block,
                        variants: None,
                    },
                    range,
                );
                self.current = Some(then_block);
                self.lower_into(*then_branch, dest);
                self.goto(join, range);
                self.current = Some(else_block);
                match else_branch {
                    Some(else_branch) => self.lower_into(*else_branch, dest),
                    None => self.assign_unit(dest, range),
                }
                self.goto(join, range);
                self.current = Some(join);
            }
            Expr::Loop {
                body: loop_body,
                source,
            } => {
                let head = self.new_block();
                let exit = self.new_block();
                self.goto(head, range);
                self.current = Some(head);
                self.loops.insert(
                    expr,
                    LoopScope {
                        break_block: exit,
                        continue_block: head,
                        dest: dest.clone(),
                        scope_depth: self.scopes.len(),
                    },
                );
                if *source == flux_hir::LoopSource::Block {
                    self.lower_into(*loop_body, dest);
                } else {
                    // A loop body is a temporary scope for each iteration.
                    // Pre-2024 tail expressions may outlive the body's block
                    // locals, but must end before the next iteration begins.
                    self.scoped(ScopeKind::Temps, range, |b| {
                        b.lower_operand(*loop_body);
                    });
                }
                self.loops.remove(expr);
                self.goto(
                    if *source == flux_hir::LoopSource::Block {
                        exit
                    } else {
                        head
                    },
                    range,
                );
                self.current = Some(exit);
            }
            Expr::Break { value, target } => {
                let scope = target.and_then(|t| self.loops.get(t).cloned());
                let Some(scope) = scope else {
                    self.bug("`break` outside a loop", range);
                    return;
                };
                match value {
                    Some(value) => self.lower_into(*value, &scope.dest),
                    None => self.assign_unit(&scope.dest, range),
                }
                self.leave_scopes(scope.scope_depth, true, range);
                self.goto(scope.break_block, range);
            }
            Expr::Continue { target } => match target.and_then(|t| self.loops.get(t).cloned()) {
                Some(scope) => {
                    self.leave_scopes(scope.scope_depth, true, range);
                    self.goto(scope.continue_block, range);
                }
                None => self.bug("`continue` outside a loop", range),
            },
            Expr::Return { value } => {
                let ret = Body::RETURN.into();
                match value {
                    Some(value) => self.lower_into(*value, &ret),
                    None => self.assign_unit(&ret, range),
                }
                self.leave_scopes(0, false, range);
                self.terminate(TerminatorKind::Return, range);
            }
            Expr::Call { callee, args } if let Some(&method) = self.types.methods.get(expr) => {
                let receiver = self.adjusted_receiver(expr, *callee, method);
                // The arguments, as the tuple the trait's method takes.
                let instance = self.types.calls[expr];
                let tupled = instance.args.get(1).copied().unwrap_or(Ty::UNIT);
                let tupled = self.normalize(tupled);
                let operands = self.body.lists[*args]
                    .iter()
                    .map(|&arg| self.lower_operand(arg))
                    .collect();
                let tuple = self.temp(tupled);
                self.assign(
                    &tuple.into(),
                    Rvalue::Aggregate(AggregateKind::Tuple, operands),
                    range,
                );
                let operands = vec![receiver, Operand::Move(tuple.into())];
                self.record_call_regions(expr);
                self.call(instance.function, instance.args, operands, dest, range);
            }
            Expr::Call { args, .. }
                if let Some(&(strukt, variant)) = self.types.associated_variants.get(expr) =>
            {
                let operands = self.body.lists[*args]
                    .iter()
                    .map(|&arg| self.lower_operand(arg))
                    .collect();
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), operands),
                    range,
                );
            }
            Expr::Call { callee, args } => match body.exprs[*callee] {
                Expr::Path(Res::Function(_) | Res::Assoc { .. })
                    if self.types.consts.get(*callee).is_none() =>
                {
                    let Some(&instance) = self.types.calls.get(*callee) else {
                        self.bug("a call of a function not resolved", range);
                        return;
                    };
                    if self.items.functions[instance.function].intrinsic
                        == Some(flux_hir::Intrinsic::CoroutineAwait)
                    {
                        let argument = self.body.lists[*args][0];
                        let Expr::Ref { expr: future, .. } = self.body.exprs[argument] else {
                            unreachable!("await owns a borrowed temporary");
                        };
                        // HIR wraps the operand in a synthetic block to make
                        // its moved value a place for polling. Keep the
                        // operand's temporaries in the enclosing scope.
                        let Expr::Block {
                            tail: Some(operand),
                            ..
                        } = self.body.exprs[future]
                        else {
                            unreachable!("await has a synthetic operand block");
                        };
                        self.lower_await(instance, *callee, operand, dest, range);
                        return;
                    }
                    let args = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.record_call_regions(*callee);
                    self.call(instance.function, instance.args, args, dest, range);
                }
                Expr::Path(Res::Struct(strukt)) => {
                    let operands = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Struct(strukt), operands),
                        range,
                    );
                }
                Expr::Path(Res::Variant(strukt, variant)) => {
                    let operands = self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg))
                        .collect();
                    self.assign(
                        dest,
                        Rvalue::Aggregate(AggregateKind::Variant(strukt, variant), operands),
                        range,
                    );
                }
                // A value of a function item's or pointer's type.
                _ => {
                    let adjusted = self.types.field_derefs.get(expr).copied().map(|count| {
                        let overloads = self.overloads_of(expr);
                        self.lower_place_deref(*callee, count, &overloads)
                    });
                    let mut callable = adjusted
                        .as_ref()
                        .map_or_else(|| self.expr_ty(*callee), |place| self.place_ty(place));
                    let mut derefs = 0;
                    while let TyKind::Ref(_, pointee) = callable.kind() {
                        callable = pointee;
                        derefs += 1;
                    }
                    match callable.kind() {
                        TyKind::FnDef(def) => {
                            let place = if flux_ty::regions::slots(self.items, callable) != 0 {
                                let place = adjusted.or_else(|| {
                                    (derefs != 0)
                                        .then(|| self.lower_place_deref(*callee, derefs, &[]))
                                });
                                let value = match place {
                                    Some(place) => self.read(place),
                                    None => self.lower_operand(*callee),
                                };
                                match value {
                                    Operand::Copy(place) | Operand::Move(place) => Some(place),
                                    Operand::Const(_) => {
                                        self.bug("missing function item place", range);
                                        return;
                                    }
                                }
                            } else {
                                self.lower_operand(*callee);
                                None
                            };
                            let args = self.body.lists[*args]
                                .iter()
                                .map(|&arg| self.lower_operand(arg))
                                .collect();
                            if let Some(place) = place {
                                let block = self.block();
                                self.item_callees.insert(block, place);
                            }
                            self.call(def.function, def.args, args, dest, range);
                        }
                        TyKind::FnPtr(sig) => {
                            let callee = if let Some(place) = adjusted {
                                self.read(place)
                            } else if derefs == 0 {
                                self.lower_operand(*callee)
                            } else {
                                let place = self.lower_place_deref(*callee, derefs, &[]);
                                self.read(place)
                            };
                            let args = self.body.lists[*args]
                                .iter()
                                .map(|&arg| self.lower_operand(arg))
                                .collect();
                            let target = (sig.ret() != Ty::NEVER).then(|| self.new_block());
                            self.terminate(
                                TerminatorKind::CallIndirect {
                                    callee,
                                    args,
                                    dest: dest.clone(),
                                    target,
                                },
                                range,
                            );
                            self.current = target;
                        }
                        _ => self.bug("a call of a value that is not callable", range),
                    }
                }
            },
            Expr::MethodCall { receiver, args, .. }
                if let Some(&method) = self.types.methods.get(expr) =>
            {
                let receiver = self.adjusted_receiver(expr, *receiver, method);
                let mut operands = vec![receiver];
                operands.extend(
                    self.body.lists[*args]
                        .iter()
                        .map(|&arg| self.lower_operand(arg)),
                );
                let instance = self.types.calls[expr];
                if let (Some(block), Some(name)) =
                    (self.current, self.source_map.expr_fields.get(expr))
                    && let Some(name) = name.first()
                {
                    self.fn_spans.insert(block, name.start());
                }
                self.record_call_regions(expr);
                self.call(instance.function, instance.args, operands, dest, range);
            }
            Expr::MethodCall { receiver, args, .. } => {
                // CStr::as_ptr erases the length metadata from its reference.
                let receiver = self.lower_operand(*receiver);
                for &arg in self.body.lists[*args].iter() {
                    self.lower_operand(arg);
                }
                let ty = self.place_ty(dest);
                self.assign(dest, Rvalue::Cast(receiver, ty), range);
            }
            Expr::Unary { .. } | Expr::Binary { .. }
                if let Some(&instance) = self.types.overloads.get(expr) =>
            {
                self.lower_overloaded(expr, instance, dest, range);
            }
            Expr::Unary {
                op: UnaryOp::Neg,
                operand: inner,
            } if matches!(body.exprs[*inner], Expr::Literal(Literal::Int { .. })) => {
                let operand = self.lower_operand(expr);
                self.assign(dest, Rvalue::Use(operand), range);
            }
            Expr::Unary { op, operand } => {
                let operand = self.lower_operand(*operand);
                let op = match op {
                    UnaryOp::Neg => UnOp::Neg,
                    _ => UnOp::Not,
                };
                self.assign(dest, Rvalue::UnaryOp(op, operand), range);
            }
            Expr::Binary { op, lhs, rhs } => match op {
                BinaryOp::Logic(logic) => self.lower_logic(*logic, *lhs, *rhs, dest, range),
                BinaryOp::Arith(arith) => {
                    let lhs_ty = self.expr_ty(*lhs);
                    let l = self.lower_operand(*lhs);
                    let r = self.lower_operand(*rhs);
                    let rvalue = self.arith(*arith, l, r, lhs_ty, range);
                    self.assign(dest, rvalue, range);
                }
                BinaryOp::Cmp(cmp) => {
                    let l = self.lower_operand(*lhs);
                    // Reading an uninhabited operand cannot reach the comparison.
                    // Keep the read for initialization checking and end the path.
                    if self.value_ty(*lhs) == Ty::NEVER {
                        if self.current.is_some() {
                            self.terminate(TerminatorKind::Unreachable, self.range(*lhs));
                        }
                        return;
                    }
                    let r = self.lower_operand(*rhs);
                    if self.value_ty(*rhs) == Ty::NEVER {
                        if self.current.is_some() {
                            self.terminate(TerminatorKind::Unreachable, self.range(*rhs));
                        }
                        return;
                    }
                    self.assign(dest, Rvalue::BinaryOp(comparison_binop(*cmp), l, r), range);
                }
                BinaryOp::Assign(arith) => {
                    self.lower_assign(*arith, *lhs, *rhs, range);
                    self.assign_unit(dest, range);
                }
            },
            Expr::Try { expr: operand } => self.lower_try(expr, *operand, dest, range),
            Expr::Cast { expr: inner, .. } => {
                let ty = self.expr_ty(expr);
                // Raw pointer casts can change nested reference lifetimes
                // even when their erased types agree. Preserve the cast so
                // region checking does not turn it into a reference coercion.
                if self.value_ty(*inner) == ty && !matches!(ty.kind(), TyKind::RawPtr(..)) {
                    self.lower_into(*inner, dest);
                    return;
                }
                // A unit variant's path is its discriminant, as in rustc,
                // which needs the value of that variant's discriminant only;
                // other values of a fieldless enum are cast through it.
                let operand = if let Expr::Path(Res::Variant(strukt, variant)) =
                    self.body.exprs[*inner]
                {
                    self.variant_discriminant(strukt, variant, range)
                } else if matches!(self.normalize(self.expr_ty(*inner)).kind(), TyKind::Adt(..)) {
                    // The cast takes the value: moves it unless it is `Copy`.
                    let mut place = self.lower_place(*inner);
                    if let Operand::Move(_) = self.read(place.clone()) {
                        let inner_ty = self.expr_ty(*inner);
                        let value = self.temp(inner_ty);
                        self.assign(&value.into(), Rvalue::Use(Operand::Move(place)), range);
                        if self.needs_drop(inner_ty) {
                            self.drop_operand(value, range);
                        }
                        place = value.into();
                    }
                    let int = self
                        .typed
                        .sigs
                        .discriminant_ty(self.normalize(self.expr_ty(*inner)));
                    let discriminant = self.temp(Ty::int(int.unwrap_or(IntTy::Isize)));
                    self.assign(&discriminant.into(), Rvalue::Discriminant(place), range);
                    Operand::Copy(discriminant.into())
                } else {
                    self.lower_operand(*inner)
                };
                self.assign(dest, Rvalue::Cast(operand, ty), range);
            }
        }
    }

    /// An operator on a type other than the integers and `bool`: a call
    /// of its trait's method, `instance`, with the operands by value, by
    /// reference for comparisons (`PartialEq::eq(&a, &b)`), or as they
    /// are for comparisons of references, whose referents are compared,
    /// and the left one by mutable reference for compound assignments.
    pub(super) fn lower_overloaded(
        &mut self,
        expr: ExprId,
        instance: flux_ty::Instance,
        dest: &Place,
        range: TextRange,
    ) {
        let args = match self.body.exprs[expr] {
            Expr::Unary { operand, .. } => vec![self.lower_operand(operand)],
            Expr::Binary {
                op: BinaryOp::Cmp(cmp),
                lhs,
                rhs,
            } if self.types.compared_refs.get(expr).is_some() => {
                if !matches!(cmp, CmpOp::Eq | CmpOp::Ne)
                    && let TyKind::Ref(Mutability::Mut, _) = self.expr_ty(lhs).kind()
                {
                    self.mut_ordered_operands(lhs, rhs)
                } else {
                    vec![self.shared_operand(lhs), self.shared_operand(rhs)]
                }
            }
            Expr::Binary {
                op: BinaryOp::Cmp(_),
                lhs,
                rhs,
            } => vec![
                self.borrow(lhs, Mutability::Not),
                self.borrow(rhs, Mutability::Not),
            ],
            Expr::Binary {
                op: BinaryOp::Assign(_),
                lhs,
                rhs,
            } => {
                let lhs = self.borrow(lhs, Mutability::Mut);
                vec![lhs, self.lower_operand(rhs)]
            }
            Expr::Binary { lhs, rhs, .. } => {
                vec![self.lower_operand(lhs), self.lower_operand(rhs)]
            }
            _ => unreachable!("only operators are overloaded"),
        };
        self.call(instance.function, instance.args, args, dest, range);
    }

    /// `expr`, a reference, as a shared one: a `&mut` is reborrowed
    /// (`&*r`), as rustc's `impl PartialEq<&mut B> for &A` takes it by
    /// reference rather than moving it.
    pub(super) fn shared_operand(&mut self, expr: ExprId) -> Operand {
        let TyKind::Ref(Mutability::Mut, pointee) = self.expr_ty(expr).kind() else {
            return self.lower_operand(expr);
        };
        let range = self.range(expr);
        let place = self.lower_place_deref(expr, 1, &[]);
        let temp = self.temp(Ty::new(TyKind::Ref(Mutability::Not, pointee)));
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Not,
            place,
            two_phase: false,
        };
        self.assign(&temp.into(), rvalue, range);
        Operand::Copy(temp.into())
    }

    /// The operands of `a < b` where `a` and `b` are `&mut` references:
    /// as rustc's `PartialOrd::lt(&a, &mut *b)`, which borrows `a` and
    /// reborrows `b` mutably, so `m < m` is E0502; then shared
    /// references to what they point to, which `core`'s impl for `&mut`
    /// would pass on.
    pub(super) fn mut_ordered_operands(&mut self, lhs: ExprId, rhs: ExprId) -> Vec<Operand> {
        let place = self.lower_place(lhs);
        let ty = Ty::new(TyKind::Ref(Mutability::Not, self.place_ty(&place)));
        let l = self.temp(ty);
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Not,
            place,
            two_phase: false,
        };
        self.assign(&l.into(), rvalue, self.range(lhs));
        let place = self.lower_place_deref(rhs, 1, &[]);
        let ty = Ty::new(TyKind::Ref(Mutability::Mut, self.place_ty(&place)));
        let r = self.temp(ty);
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability: Mutability::Mut,
            place,
            two_phase: false,
        };
        self.assign(&r.into(), rvalue, self.range(rhs));
        [
            (Place::from(l).deref().deref(), lhs),
            (Place::from(r).deref(), rhs),
        ]
        .into_iter()
        .map(|(place, expr)| {
            let ty = Ty::new(TyKind::Ref(Mutability::Not, self.place_ty(&place)));
            let temp = self.temp(ty);
            let rvalue = Rvalue::Ref {
                raw: false,
                mutability: Mutability::Not,
                place,
                two_phase: false,
            };
            self.assign(&temp.into(), rvalue, self.range(expr));
            Operand::Copy(temp.into())
        })
        .collect()
    }

    /// `operand?`: moves the `Option` or `Result` into a temporary, as
    /// rustc's `Try::branch(operand)` takes it, and tests its variant.
    /// The `Some` or `Ok` value goes to `dest`; otherwise the function
    /// returns `None`, or `Err` with the error, converted by `From::from`
    /// if type checking said so, dropping what is in scope as `return`
    /// does. Either way the temporary is moved out of, so it needs no
    /// drop.
    /// `operand?`: its value, or a return of what it breaks with. A
    /// `Poll` operand wraps its `Result` in `Poll::Ready` and maybe
    /// `Option::Some`, whose other variants are the value's; a `Poll`
    /// return type wraps the residual the same way.
    pub(super) fn lower_try(
        &mut self,
        expr: ExprId,
        operand: ExprId,
        dest: &Place,
        range: TextRange,
    ) {
        let ty = self.expr_ty(operand);
        let temp = self.temp(ty);
        self.lower_into(operand, &temp.into());
        let (layers, base_ty) = self.try_layers(ty);
        let TyKind::Adt(adt, _) = base_ty.kind() else {
            self.bug("`?` on neither `Option` nor `Result`", range);
            return;
        };
        let strukt = adt.strukt;
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)) == Some(&strukt);
        let option = lang("Option");
        let (value, residual) = if option {
            ("Some", "None")
        } else if lang("ControlFlow") {
            ("Continue", "Break")
        } else {
            ("Ok", "Err")
        };
        let data = &self.items.structs[strukt];
        let (Some(value), Some(residual)) = (
            data.variant_named(Symbol::intern(value)),
            data.variant_named(Symbol::intern(residual)),
        ) else {
            self.bug("`?` without its variants", range);
            return;
        };
        // The types of the output's layers, outermost first, then its
        // value's.
        let mut out_types = vec![self.expr_ty(expr)];
        for _ in &layers {
            let inner = match out_types.last().map(|t| t.kind()) {
                Some(TyKind::Adt(_, args)) => args.first().copied().unwrap_or(Ty::ERROR),
                _ => Ty::ERROR,
            };
            out_types.push(inner);
        }
        // Where the layers' values meet; without layers, the value
        // continues where it was read.
        let join = (!layers.is_empty()).then(|| self.new_block());
        let mut place = PatPlace::from(Place::from(temp));
        let mut base = Place::from(temp);
        for (i, &(layer, wanted, other)) in layers.iter().enumerate() {
            let pass = self.new_block();
            place = self.test_variant(layer, wanted, place, pass, range);
            let resolved = self.resolve(place, range);
            let next = self.current;
            self.current = Some(pass);
            let other = Rvalue::Aggregate(AggregateKind::Variant(layer, other), Vec::new());
            self.wrap_try(&layers[..i], &out_types, other, dest, range);
            if let Some(join) = join {
                self.goto(join, range);
            }
            self.current = next;
            place = PatPlace::from(resolved.field(0));
            base = base.downcast(wanted).field(0);
        }
        let fail = self.new_block();
        let place = self.test_variant(strukt, value, place, fail, range);
        let place = self.resolve(place, range);
        let output = self.read(place.field(0));
        self.wrap_try(&layers, &out_types, Rvalue::Use(output), dest, range);
        let next = match join {
            Some(join) => {
                self.goto(join, range);
                Some(join)
            }
            None => self.current,
        };
        self.current = Some(fail);
        let fields = if option {
            Vec::new()
        } else {
            let error = self.read(base.downcast(residual).field(0));
            match self.types.try_conversions.get(expr) {
                Some(&instance) => {
                    let converted = self.temp(instance.args[0]);
                    self.call(
                        instance.function,
                        instance.args,
                        vec![error],
                        &converted.into(),
                        range,
                    );
                    vec![self.read(converted.into())]
                }
                None => vec![error],
            }
        };
        let ret_ty = self.locals[Body::RETURN].ty;
        let (ret_layers, ret_base) = self.try_layers(ret_ty);
        let mut ret_types = vec![ret_ty];
        let mut ty = ret_ty;
        for _ in &ret_layers {
            ty = match ty.kind() {
                TyKind::Adt(_, args) => args.first().copied().unwrap_or(Ty::ERROR),
                _ => Ty::ERROR,
            };
            ret_types.push(ty);
        }
        let ret_strukt = match ret_base.kind() {
            TyKind::Adt(adt, _) => adt.strukt,
            _ => strukt,
        };
        let rvalue = Rvalue::Aggregate(AggregateKind::Variant(ret_strukt, residual), fields);
        self.wrap_try(&ret_layers, &ret_types, rvalue, &Body::RETURN.into(), range);
        self.leave_scopes(0, false, range);
        self.terminate(TerminatorKind::Return, range);
        self.current = next;
    }

    /// The `Poll::Ready` and `Option::Some` layers around the `Result` in
    /// `ty`, outermost first, as (enum, wrapping variant, other variant),
    /// and what they wrap; no layers unless `ty` is a `Poll` of one.
    pub(super) fn try_layers(&self, ty: Ty) -> (Vec<(StructId, u32, u32)>, Ty) {
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)).copied();
        let variants = |strukt: StructId, a: &str, b: &str| {
            let data = &self.items.structs[strukt];
            data.variant_named(Symbol::intern(a))
                .zip(data.variant_named(Symbol::intern(b)))
        };
        let inner = |ty: Ty| match ty.kind() {
            TyKind::Adt(adt, args) => Some((adt.strukt, args.first().copied()?)),
            _ => None,
        };
        let mut layers = Vec::new();
        let Some((poll, ready)) = inner(ty).filter(|&(s, _)| Some(s) == lang("Poll")) else {
            return (layers, ty);
        };
        let Some((r, p)) = variants(poll, "Ready", "Pending") else {
            return (layers, ty);
        };
        layers.push((poll, r, p));
        let mut base = ready;
        if let Some((option, some)) = inner(ready).filter(|&(s, _)| Some(s) == lang("Option"))
            && inner(some).is_some_and(|(s, _)| Some(s) == lang("Result"))
            && let Some((s, n)) = variants(option, "Some", "None")
        {
            layers.push((option, s, n));
            base = some;
        }
        (layers, base)
    }

    /// Assigns `inner`, of type `types[layers.len()]`, to `dest` inside
    /// the wrapping variants of `layers`, whose types are `types`.
    pub(super) fn wrap_try(
        &mut self,
        layers: &[(StructId, u32, u32)],
        types: &[Ty],
        inner: Rvalue,
        dest: &Place,
        range: TextRange,
    ) {
        let mut rvalue = inner;
        for (i, &(strukt, wrapping, _)) in layers.iter().enumerate().rev() {
            let temp = self.temp(types[i + 1]);
            self.assign(&temp.into(), rvalue, range);
            let value = self.read(temp.into());
            rvalue = Rvalue::Aggregate(AggregateKind::Variant(strukt, wrapping), vec![value]);
        }
        self.assign(dest, rvalue, range);
    }

    /// A reference to what `expr` denotes, in a temporary.
    pub(super) fn borrow(&mut self, expr: ExprId, mutability: Mutability) -> Operand {
        let range = self.range(expr);
        let place = self.lower_place(expr);
        let temp = self.temp(Ty::new(TyKind::Ref(mutability, self.place_ty(&place))));
        let rvalue = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: mutability == Mutability::Mut,
        };
        self.assign(&temp.into(), rvalue, range);
        self.read(temp.into())
    }

    pub(super) fn record_call_regions(&mut self, expr: ExprId) {
        let Some(tables) = self.types.call_regions.get(expr) else {
            return;
        };
        if self.const_closure.is_some()
            && tables.iter().any(|(_, table)| {
                table
                    .iter()
                    .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
            })
        {
            self.errors.push(flux_hir::Diagnostic::new(
                self.range(expr),
                "named type argument lifetimes in constant closures are not supported yet",
            ));
            return;
        }
        let tables = tables.clone();
        let block = self.block();
        self.call_regions.insert(block, tables);
    }

    /// Build both exits before drop elaboration so cancellation uses the same
    /// initialization flags and partial-move analysis as ordinary scope exit.
    /// The constant-false fork is a compiler marker: coroutine specialization
    /// enters its cleanup arm only when the suspended future is destroyed.
    pub(super) fn lower_await(
        &mut self,
        instance: flux_ty::Instance,
        callee: ExprId,
        future: ExprId,
        dest: &Place,
        range: TextRange,
    ) {
        let future_local = self.temp_for(future);
        let reference = self.temp(Ty::new(TyKind::Ref(
            Mutability::Mut,
            self.locals[future_local].ty,
        )));
        self.assign(
            &reference.into(),
            Rvalue::Ref {
                raw: false,
                mutability: Mutability::Mut,
                place: future_local.into(),
                two_phase: false,
            },
            range,
        );
        // The pending path has no output yet. Keep this result out of scope
        // cleanup; the ready path immediately moves it into the destination.
        let output = self.locals.alloc(LocalDecl {
            ty: self.place_ty(dest),
            kind: LocalKind::Temp,
        });
        self.record_call_regions(callee);
        self.call(
            instance.function,
            instance.args,
            vec![Operand::Move(reference.into())],
            &output.into(),
            range,
        );
        let cancel = self.new_block();
        let ready = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Const(Constant::Bool(false)),
                targets: vec![(1, cancel)],
                otherwise: ready,
                variants: None,
            },
            range,
        );
        self.current = Some(cancel);
        self.leave_scopes(0, false, range);
        self.terminate(TerminatorKind::Unreachable, range);
        self.current = Some(ready);
        self.drop_place(future_local.into(), range);
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::StorageDead(future_local),
            range,
        });
        self.assign(dest, Rvalue::Use(self.read(output.into())), range);
    }

    /// Calls `func` with generic arguments `generic_args`, storing the
    /// result in `dest`.
    /// Trusted library mode branches share one type graph but retain only the
    /// selected implementation in MIR, including when optimization is disabled.
    pub(super) fn panic_strategy_condition(&self, expression: ExprId) -> Option<bool> {
        let Expr::Call { callee, .. } = self.body.exprs[expression] else {
            return None;
        };
        let instance = self.types.calls.get(callee)?;
        (self.items.functions[instance.function].intrinsic
            == Some(flux_hir::Intrinsic::PanicUnwindEnabled))
        .then_some(self.panic_strategy == crate::PanicStrategy::Unwind)
    }

    pub(super) fn call(
        &mut self,
        func: FunctionId,
        generic_args: GenericArgs,
        args: Vec<Operand>,
        dest: &Place,
        range: TextRange,
    ) {
        if self.items.functions[func].intrinsic == Some(flux_hir::Intrinsic::PanicUnwindEnabled) {
            self.assign(
                dest,
                Rvalue::Use(Operand::Const(Constant::Bool(
                    self.panic_strategy == crate::PanicStrategy::Unwind,
                ))),
                range,
            );
            return;
        }
        let returns = self.typed.sigs[func].ret.subst(generic_args) != Ty::NEVER;
        let target = returns.then(|| self.new_block());
        self.terminate(
            TerminatorKind::Call {
                func,
                generic_args,
                args,
                dest: dest.clone(),
                target,
            },
            range,
        );
        self.current = target;
    }

    /// `S { a: 1, b, ..base }`: the given fields in source order, then
    /// the rest read from `base`, which is moved out of only for fields
    /// that are not `Copy`.
    pub(super) fn lower_record(
        &mut self,
        strukt: StructId,
        variant: u32,
        fields: &[(Symbol, ExprId)],
        spread: Option<ExprId>,
        dest: &Place,
        range: TextRange,
    ) {
        if self.items.structs[strukt].is_union {
            if let Some(&(name, value)) = fields.first() {
                let operand = self.lower_operand(value);
                let field = self.struct_field(strukt, variant, name);
                self.assign(
                    dest,
                    Rvalue::Aggregate(AggregateKind::Union(strukt, field), vec![operand]),
                    range,
                );
            }
            return;
        }
        let count = self.items.structs[strukt].variant(variant).fields.len();
        let mut operands: Vec<Option<Operand>> = vec![None; count];
        for &(name, value) in fields {
            let operand = self.lower_operand(value);
            operands[self.struct_field(strukt, variant, name) as usize] = Some(operand);
        }
        if let Some(base_expr) = spread {
            // A closure may capture only the fields read.
            let base = self.pat_place(base_expr);
            if self.const_context
                && let PatPlace::Place(base) = &base
                && base.projection.is_empty()
                && self.needs_drop(self.locals[base.local].ty)
                && const_value_is_dropless(
                    self.hir,
                    self.typed,
                    self.body,
                    self.types,
                    base_expr,
                    &mut Default::default(),
                )
            {
                self.dropless_spreads.insert(base.local);
            }
            for (i, operand) in operands.iter_mut().enumerate() {
                if operand.is_none() {
                    let field = self.resolve(base.field(i as u32), self.range(base_expr));
                    *operand = Some(self.read(field));
                }
            }
        }
        let operands = operands
            .into_iter()
            .map(|o| o.unwrap_or(Operand::Const(Constant::Unit)))
            .collect();
        let kind = self.aggregate(strukt, variant);
        self.assign(dest, Rvalue::Aggregate(kind, operands), range);
    }

    pub(super) fn lower_stmt(&mut self, stmt: &Stmt) {
        match *stmt {
            Stmt::Let {
                pat,
                init,
                else_branch,
                ..
            } => {
                let scope = self
                    .scopes
                    .iter()
                    .rposition(|s| s.kind != ScopeKind::Temps)
                    .expect("bodies have a scope");
                let at = self.scopes[scope].locals.len();
                self.declare_bindings(pat);
                self.annotate_let_bindings(pat);
                let Some(init) = init else {
                    return;
                };
                let mut extended = Vec::new();
                self.extending_refs(init, &mut extended);
                let saved = (
                    std::mem::replace(&mut self.extended_refs, extended),
                    self.extend_at.replace((scope, at)),
                );
                if let Some(else_branch) = else_branch {
                    self.lower_let_else(pat, init, else_branch, scope, at);
                } else {
                    self.lower_let(pat, init);
                }
                (self.extended_refs, self.extend_at) = saved;
            }
            Stmt::Expr { expr, .. } => {
                // A value no one uses is dropped at the end of the
                // statement.
                if self.needs_drop(self.expr_ty(expr)) {
                    self.temp_for(expr);
                } else {
                    self.lower_operand(expr);
                }
            }
        }
    }

    /// `a && b` is `if a { b } else { false }`; `a || b` is
    /// `if a { true } else { b }`.
    pub(super) fn lower_logic(
        &mut self,
        op: LogicOp,
        lhs: ExprId,
        rhs: ExprId,
        dest: &Place,
        range: TextRange,
    ) {
        let l = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(lhs));
        let rhs_block = self.new_block();
        let short_block = self.new_block();
        let join = self.new_block();
        let (on_false, on_true, short_value) = match op {
            LogicOp::And => (short_block, rhs_block, false),
            LogicOp::Or => (rhs_block, short_block, true),
        };
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: l,
                targets: vec![(0, on_false)],
                otherwise: on_true,
                variants: None,
            },
            range,
        );
        self.current = Some(rhs_block);
        self.scoped(ScopeKind::Temps, range, |b| b.lower_into(rhs, dest));
        self.goto(join, range);
        self.current = Some(short_block);
        self.assign(
            dest,
            Rvalue::Use(Operand::Const(Constant::Bool(short_value))),
            range,
        );
        self.goto(join, range);
        self.current = Some(join);
    }

    /// `place = rhs` and `place op= rhs`. The right side is evaluated
    /// first, and the assignment itself carries the whole expression's
    /// range, where rustc reports assignment errors.
    pub(super) fn lower_assign(
        &mut self,
        op: Option<ArithOp>,
        lhs: ExprId,
        rhs: ExprId,
        range: TextRange,
    ) {
        if op.is_none() && matches!(self.body.exprs[lhs], Expr::Tuple(_)) {
            // Evaluate the complete right side before evaluating any left
            // place. Each component moves from this temporary exactly once.
            let value = self.temp_for(rhs);
            self.lower_tuple_assign(lhs, value.into(), range);
            return;
        }
        if !is_place(self.body, self.types, lhs) {
            self.bug("an assignment to a value", range);
            return;
        }
        match op {
            None => {
                let value = self.lower_operand(rhs);
                let place = self.lower_place(lhs);
                if self.needs_drop(self.place_ty(&place)) {
                    // A whole binding's drop is its own, wherever it is.
                    let declared = self.scopes.iter().find_map(|scope| {
                        let found = scope.locals.iter().find(|&&(l, _)| l == place.local);
                        found
                            .filter(|_| place.projection.is_empty())
                            .map(|&(_, r)| r)
                    });
                    let drop_range = declared.unwrap_or_else(|| self.range(lhs));
                    self.drop_and_replace(&place, value, drop_range, range);
                } else {
                    self.assign(&place, Rvalue::Use(value), range);
                }
            }
            Some(arith) => {
                let r = self.lower_operand(rhs);
                let place = self.lower_place(lhs);
                let ty = self.place_ty(&place);
                let current = self.temp(ty);
                self.assign(
                    &current.into(),
                    Rvalue::Use(Operand::Copy(place.clone())),
                    range,
                );
                let rvalue = self.arith(arith, Operand::Copy(current.into()), r, ty, range);
                self.assign(&place, rvalue, range);
            }
        }
    }

    pub(super) fn lower_tuple_assign(&mut self, lhs: ExprId, source: Place, range: TextRange) {
        if let Expr::Tuple(fields) = self.body.exprs[lhs] {
            let body = self.body;
            for (index, field) in body.lists[fields].iter().copied().enumerate() {
                self.lower_tuple_assign(field, source.clone().field(index as u32), range);
            }
        } else {
            let place = self.lower_place(lhs);
            let value = self.read(source);
            if self.needs_drop(self.place_ty(&place)) {
                self.drop_and_replace(&place, value, self.range(lhs), range);
            } else {
                self.assign(&place, Rvalue::Use(value), range);
            }
        }
    }

    pub(super) fn arith(
        &mut self,
        op: ArithOp,
        l: Operand,
        r: Operand,
        ty: Ty,
        range: TextRange,
    ) -> Rvalue {
        let op = arithmetic_binop(op);
        if let (BinOp::Div | BinOp::Rem, Some(int)) = (op, ty.as_int()) {
            self.check_division(op, &l, &r, int, range);
        }
        Rvalue::BinaryOp(op, l, r)
    }

    /// Asserts that `r` is not zero and, for signed types, that `l / r` is
    /// not `MIN / -1`.
    pub(super) fn check_division(
        &mut self,
        op: BinOp,
        l: &Operand,
        r: &Operand,
        int: IntTy,
        range: TextRange,
    ) {
        let (zero_msg, overflow_msg) = if op == BinOp::Div {
            (
                AssertMessage::DivisionByZero(l.clone()),
                AssertMessage::DivisionOverflow(l.clone(), r.clone()),
            )
        } else {
            (
                AssertMessage::RemainderByZero(l.clone()),
                AssertMessage::RemainderOverflow(l.clone(), r.clone()),
            )
        };
        // A constant divisor needs only the checks it could fail.
        let divisor = match r {
            Operand::Const(Constant::Int { bits, .. }) => Some(*bits),
            _ => None,
        };
        let minus_one = Constant::int(-1, int);
        if divisor.is_none() || divisor == Some(0) {
            let is_zero = self.temp(Ty::BOOL);
            let zero = Operand::Const(Constant::int(0, int));
            self.assign(
                &is_zero.into(),
                Rvalue::BinaryOp(BinOp::Eq, r.clone(), zero),
                range,
            );
            self.assert(Operand::Copy(is_zero.into()), false, zero_msg, range);
        }
        let may_be_minus_one = match (divisor, minus_one) {
            (Some(bits), Constant::Int { bits: m, .. }) => bits == m,
            _ => true,
        };
        if int.is_signed() && may_be_minus_one {
            let min = if int.bits() == 128 {
                i128::MIN
            } else {
                -(1i128 << (int.bits() - 1))
            };
            let is_minus_one = self.temp(Ty::BOOL);
            self.assign(
                &is_minus_one.into(),
                Rvalue::BinaryOp(BinOp::Eq, r.clone(), Operand::Const(minus_one)),
                range,
            );
            let is_min = self.temp(Ty::BOOL);
            let min = Operand::Const(Constant::int(min, int));
            self.assign(
                &is_min.into(),
                Rvalue::BinaryOp(BinOp::Eq, l.clone(), min),
                range,
            );
            let overflows = self.temp(Ty::BOOL);
            self.assign(
                &overflows.into(),
                Rvalue::BinaryOp(
                    BinOp::BitAnd,
                    Operand::Copy(is_minus_one.into()),
                    Operand::Copy(is_min.into()),
                ),
                range,
            );
            self.assert(Operand::Copy(overflows.into()), false, overflow_msg, range);
        }
    }

    pub(super) fn assert(
        &mut self,
        cond: Operand,
        expected: bool,
        msg: AssertMessage,
        range: TextRange,
    ) {
        let next = self.new_block();
        self.terminate(
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                target: next,
            },
            range,
        );
        self.current = Some(next);
    }
}
