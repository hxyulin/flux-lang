//! Constant promotion and inline constant lowering.

use super::*;

impl Builder<'_> {
    /// Borrow a projection of a constant or promotable literal root in
    /// read-only storage. Retain the full allocation and its alignment;
    /// indexing still evaluates its ordinary bounds checks and trait call.
    pub(super) fn promoted_const_place(&mut self, expr: ExprId) -> Option<Place> {
        let written = self.types.const_arg_regions.get(expr);
        if written
            .is_some_and(|rows| !matches!(rows.as_slice(), [(flux_ty::regions::IMPL_SELF_ARG, _)]))
        {
            return None;
        }
        match self.body.exprs[expr] {
            Expr::Path(res) => {
                let constant = self.const_of(expr, res)?;
                let ty = self.own_ty(expr);
                if (self.needs_drop(ty)
                    || flux_solve::traits::has_interior_mutability(
                        self.items,
                        &self.typed.sigs,
                        ty,
                    ))
                    && self.promotable(expr).is_none()
                {
                    return None;
                }
                if !constant.args.is_empty() || written.is_some() {
                    let reference = Ty::new(TyKind::Ref(Mutability::Not, ty));
                    let pointer = self.temp(reference);
                    if let Some(written) = written {
                        self.operand_type_args.insert(pointer, written.clone());
                    }
                    self.assign(
                        &pointer.into(),
                        Rvalue::Use(Operand::Const(Constant::ItemRef {
                            id: constant.konst,
                            args: constant.args,
                            ty: reference,
                        })),
                        self.range(expr),
                    );
                    return Some(Place::from(pointer).deref());
                }
                Some(self.static_place(constant.konst, self.range(expr)))
            }
            Expr::Field { expr: base, .. }
                if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let place = self.promoted_const_place(base)?;
                Some(place.field(self.field_index(expr)))
            }
            Expr::Index { base, index }
                if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let place = self.promoted_const_place(base)?;
                if let Some(&instance) = self.types.overloads.get(expr) {
                    Some(self.overloaded_index_from(expr, (base, index), instance, Some(place)))
                } else {
                    Some(self.index(place, index, self.range(expr)))
                }
            }
            _ => self.promoted_literal_place(expr, Mutability::Not),
        }
    }

    /// Pure literal storage shared by explicit projections and implicit
    /// receiver borrows. Mutable promotion is limited to the literal `[]`;
    /// there is no stored payload to mutate, drop, or constrain invariantly.
    pub(super) fn promoted_literal_place(
        &mut self,
        expr: ExprId,
        mutability: Mutability,
    ) -> Option<Place> {
        let value = if mutability == Mutability::Mut {
            match self.body.exprs[expr] {
                Expr::Array(fields) if self.body.lists[fields].is_empty() => {
                    crate::eval::Value::Aggregate(Default::default())
                }
                _ => return None,
            }
        } else {
            self.promotable(expr)?
        };
        self.check_promoted_functions(expr);
        let index = self.promoted.len() as u32;
        self.promoted.push(value);
        let ty = Ty::new(TyKind::Ref(mutability, self.own_ty(expr)));
        let pointer = self.temp(ty);
        self.assign(
            &pointer.into(),
            Rvalue::Use(Operand::Const(Constant::Promoted { index, ty })),
            self.range(expr),
        );
        Some(Place::from(pointer).deref())
    }

    /// Whether a borrow of `lhs op rhs` may evaluate it at compile time: if
    /// its operands are numbers, and it cannot panic or overflow.
    pub(super) fn promotable_operator(&self, op: BinaryOp, lhs: ExprId, rhs: ExprId) -> bool {
        if !matches!(op, BinaryOp::Arith(_) | BinaryOp::Cmp(_)) || !self.is_scalar(self.own_ty(lhs))
        {
            return false;
        }
        let float = self.own_ty(lhs).as_float().is_some();
        let divides = matches!(op, BinaryOp::Arith(ArithOp::Div | ArithOp::Rem));
        // Operands known here would have been evaluated already.
        float || !divides && (self.promotable(lhs).is_none() || self.promotable(rhs).is_none())
    }

    /// Whether a borrow of a call of `function` may evaluate it at compile
    /// time: those of `core` that rustc marks `#[rustc_promotable]`.
    pub(super) fn promotable_function(&self, function: FunctionId) -> bool {
        let data = &self.items.functions[function];
        self.items.is_core(data.loc.module)
            && data.is_const
            && match data.name.as_str() {
                "size_of" | "align_of" | "min_value" | "max_value" => data.params.is_empty(),
                "new" => matches!(
                    self.typed.sigs[function].ret.kind(),
                    TyKind::Adt(adt, _) if adt.name.as_str() == "RangeInclusive"
                ),
                _ => false,
            }
    }

    /// Qualifies an immutable temporary for static storage. Const
    /// initializers can evaluate calls. Implicit promotion requires a value
    /// whose construction does not call user code.
    /// User locals, mutation, destructors and interior-mutable stored fields
    /// cannot acquire static storage through this path.
    pub(super) fn const_temporary(&self, expr: ExprId, const_initializer: bool) -> bool {
        let mut expressions = vec![expr];
        let mut seen_exprs = rustc_hash::FxHashSet::default();
        let mut seen_types = rustc_hash::FxHashSet::default();
        while let Some(expr) = expressions.pop() {
            if !seen_exprs.insert(expr) {
                continue;
            }
            // An independently promoted shared reference already has
            // static storage. Its active value can qualify even when another
            // variant of its pointee would drop or use interior mutability.
            // An operator whose value is known does not panic.
            if matches!(
                self.body.exprs[expr],
                Expr::Ref { mutable: false, .. } | Expr::Binary { .. }
            ) && self.promotable(expr).is_some()
            {
                continue;
            }
            let ty = self
                .types
                .expr_types
                .get(expr)
                .copied()
                .unwrap_or(Ty::ERROR);
            let active_fields_are_written = const_initializer
                && match self.body.exprs[expr] {
                    Expr::Tuple(_) | Expr::Array(_) | Expr::Repeat { .. } => true,
                    Expr::Record { spread: None, .. }
                    | Expr::Path(Res::Struct(_) | Res::Variant(..)) => {
                        matches!(ty.kind(), TyKind::Adt(adt, _) if !self.items.structs[adt.strukt].is_union)
                    }
                    Expr::Call { callee, .. } => matches!(
                        self.body.exprs[callee],
                        Expr::Path(Res::Struct(_) | Res::Variant(..))
                    ),
                    _ => false,
                };
            let mut types = Vec::new();
            if active_fields_are_written {
                // The expression walk qualifies each constructed field,
                // including const call results. Inactive variants need no
                // qualification, but the aggregate's own destructor does.
                if ty == Ty::ERROR || !self.promotion_root_is_dropless_and_immutable(ty) {
                    return false;
                }
            } else {
                types.push(ty);
            }
            while let Some(ty) = types.pop() {
                if !seen_types.insert(ty) {
                    continue;
                }
                if self.needs_drop(ty) {
                    return false;
                }
                match ty.kind() {
                    TyKind::Param(_)
                    | TyKind::Infer(_)
                    | TyKind::Alias(_)
                    | TyKind::Opaque(_)
                    | TyKind::Error => return false,
                    TyKind::Adt(adt, _) => {
                        if ["cell", "ref_cell", "unsafe_cell"]
                            .iter()
                            .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
                        {
                            return false;
                        }
                        let Some(fields) = flux_solve::contents(&self.typed.sigs, ty) else {
                            return false;
                        };
                        types.extend_from_slice(fields);
                    }
                    TyKind::Array(element, _) => types.push(element),
                    TyKind::Tuple(fields) => types.extend_from_slice(fields),
                    _ => {}
                }
            }
            // An explicit const block evaluates its own body at compile time.
            // Promotion only needs to qualify the value it produces.
            if self.body.const_blocks.get(expr).is_some() {
                continue;
            }
            let args = match &self.body.exprs[expr] {
                Expr::Literal(_) | Expr::Path(Res::Const(_) | Res::ConstParam(_)) => continue,
                Expr::Path(res @ Res::Assoc { .. })
                    if const_initializer || self.const_of(expr, *res).is_some() =>
                {
                    continue;
                }
                Expr::Path(Res::Static(id))
                    if const_initializer
                        && !self.items.consts[*id].is_static_mut()
                        && self.items.consts[*id].extern_symbol.is_none() =>
                {
                    continue;
                }
                Expr::Path(Res::Struct(id))
                    if self.items.structs[*id].variant(0).kind == StructKind::Unit =>
                {
                    continue;
                }
                Expr::Path(Res::Variant(id, variant))
                    if self.items.structs[*id].variant(*variant).kind == StructKind::Unit =>
                {
                    continue;
                }
                Expr::Array(fields) | Expr::Tuple(fields) => *fields,
                Expr::Field { expr: base, .. }
                    if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
                {
                    expressions.push(*base);
                    continue;
                }
                Expr::Record { fields, spread, .. } => {
                    expressions.extend(self.body.lists[*fields].iter().map(|&(_, field)| field));
                    expressions.extend(*spread);
                    continue;
                }
                Expr::Call { callee, args } => {
                    let constructor = matches!(
                        self.body.exprs[*callee],
                        Expr::Path(Res::Struct(_) | Res::Variant(..))
                    );
                    let const_call = self.types.calls.get(*callee).is_some_and(|instance| {
                        if const_initializer {
                            self.items.functions[instance.function].is_const
                        } else {
                            self.promotable_function(instance.function)
                        }
                    });
                    if !constructor && !const_call {
                        return false;
                    }
                    *args
                }
                Expr::MethodCall { receiver, args, .. } => {
                    if !const_initializer
                        || !self.types.calls.get(expr).is_some_and(|instance| {
                            self.items.functions[instance.function].is_const
                        })
                    {
                        return false;
                    }
                    expressions.push(*receiver);
                    *args
                }
                Expr::Block {
                    stmts,
                    tail: Some(tail),
                    ..
                } if self.body.lists[*stmts].is_empty() => {
                    expressions.push(*tail);
                    continue;
                }
                Expr::Ref {
                    mutable: false,
                    expr,
                }
                | Expr::Cast { expr, .. } => {
                    // A pointer has no address at compile time.
                    if !const_initializer && ty.as_int().is_some() {
                        let from = self.own_ty(*expr);
                        let enum_ = matches!(from.kind(), TyKind::Adt(..));
                        if !enum_ && !self.is_scalar(from) {
                            return false;
                        }
                    }
                    expressions.push(*expr);
                    continue;
                }
                Expr::Repeat { value, .. } => {
                    expressions.push(*value);
                    continue;
                }
                // Constructing a capture-free closure is harmless in a
                // const call. MIR still reifies its pointer when needed.
                Expr::Closure {
                    is_async: false, ..
                } if self
                    .types
                    .closures
                    .get(expr)
                    .is_some_and(|info| info.captures.is_empty()) =>
                {
                    continue;
                }
                Expr::Unary { operand, op }
                    if (const_initializer || *op != UnaryOp::Deref)
                        && self.types.overloads.get(expr).is_none() =>
                {
                    expressions.push(*operand);
                    continue;
                }
                Expr::Binary { op, lhs, rhs }
                    if self.types.overloads.get(expr).is_none()
                        && (const_initializer || self.promotable_operator(*op, *lhs, *rhs)) =>
                {
                    expressions.extend([*lhs, *rhs]);
                    continue;
                }
                _ => return false,
            };
            expressions.extend(self.body.lists[args].iter().copied());
        }
        true
    }

    /// The value of `expr` if rustc would promote a borrow of it to a
    /// constant: literals and aggregates built without executing user code.
    /// Every stored field and nested reference must itself be promotable;
    /// runtime inputs, destructors and interior mutability keep local storage.
    pub(super) fn promotable(&self, expr: ExprId) -> Option<crate::eval::Value> {
        self.promotable_in(self.body, self.types, expr, &mut Vec::new())
    }

    pub(super) fn closure_pointer(&self, closure: Ty) -> Option<flux_ty::Instance> {
        let TyKind::Closure(_, args) = closure.kind() else {
            return None;
        };
        let once = flux_ty::fn_trait(self.items, flux_ty::ClosureKind::FnOnce)?;
        let function = self.items.traits[once].function(self.items, Symbol::intern("call_once"))?;
        let params = flux_ty::ClosureArgs::split(args).params();
        Some(flux_ty::Instance {
            function,
            args: Ty::list(&[closure, params]),
        })
    }

    /// Retain an immediate item's instantiation separately from its erased
    /// address. A distinct temporary prevents a later assignment from borrowing
    /// the proof attached to another reification of the same local.
    pub(super) fn reify_item(
        &mut self,
        expr: ExprId,
        def: flux_ty::FnDefTy,
        ty: Ty,
        source: Option<Local>,
    ) -> Operand {
        let pointer = Operand::Const(Constant::Fn {
            function: def.function,
            args: def.args,
            ty,
        });
        let written = self.types.call_regions.get(expr);
        let path = matches!(
            self.body.exprs[expr],
            Expr::Path(Res::Function(_) | Res::Assoc { .. })
        );
        let inferred = matches!(ty.kind(), TyKind::FnPtr(sig) if
            sig.regions.is_some_and(|regions| regions.free != 0))
            && self.body.inferred_function_path(expr) == Some(def.function);
        let stored = source.filter(|&local| {
            !path && !inferred && flux_ty::regions::slots(self.items, self.locals[local].ty) != 0
        });
        if stored.is_none()
            && !inferred
            && (!path
                || (written.is_none()
                    && !def
                        .args
                        .iter()
                        .any(|&ty| flux_ty::regions::slots(self.items, ty) != 0)))
        {
            return pointer;
        }
        let local = self.temp(ty);
        if let Some(source) = stored {
            self.item_reifications.insert(local, source);
        }
        let tables = written.cloned().unwrap_or_default();
        if self.const_closure.is_some()
            && tables.iter().any(|(_, row)| {
                row.iter()
                    .any(|r| matches!(r, flux_ty::regions::Region::Param(_)))
            })
        {
            self.errors.push(flux_hir::Diagnostic::new(
                self.range(expr),
                "named type argument lifetimes in constant closures are not supported yet",
            ));
        } else {
            self.operand_type_args.insert(local, tables);
        }
        self.assign(&local.into(), Rvalue::Use(pointer), self.range(expr));
        self.read(local.into())
    }

    /// Promotion removes ordinary value evaluation, but must retain each
    /// function item's region proof against its exact destination signature.
    pub(super) fn check_promoted_functions(&mut self, expr: ExprId) {
        let mut pending = vec![expr];
        while let Some(expr) = pending.pop() {
            if let Some(&ty) = self.types.reified.get(expr)
                && let TyKind::FnDef(def) = self.own_ty(expr).kind()
            {
                let pointer = self.reify_item(expr, def, ty, None);
                // A reification without generic region arguments still needs
                // its signature proof when the aggregate itself is promoted.
                if matches!(pointer, Operand::Const(_)) {
                    let local = self.temp(ty);
                    self.assign(&local.into(), Rvalue::Use(pointer), self.range(expr));
                }
            } else if let Some(&ty) = self.types.reified.get(expr)
                && matches!(self.body.exprs[expr], Expr::Closure { .. })
            {
                let local = self.temp(ty);
                self.lower_into(expr, &local.into());
            } else {
                // Only the pure expression forms admitted by promotable_in
                // can reach this walk. Named constants check their own bodies.
                match &self.body.exprs[expr] {
                    Expr::Tuple(fields) | Expr::Array(fields) => {
                        pending.extend(self.body.lists[*fields].iter().copied());
                    }
                    Expr::Repeat { value, .. } => pending.push(*value),
                    Expr::Block { tail, .. } => pending.extend(*tail),
                    Expr::Record { fields, spread, .. } => {
                        pending.extend(self.body.lists[*fields].iter().map(|(_, value)| *value));
                        pending.extend(*spread);
                    }
                    Expr::Call { args, .. } => {
                        pending.extend(self.body.lists[*args].iter().copied())
                    }
                    Expr::Ref { expr, .. } | Expr::Field { expr, .. } | Expr::Cast { expr, .. } => {
                        pending.push(*expr)
                    }
                    Expr::Index { base, index } => pending.extend([*base, *index]),
                    Expr::Binary { lhs, rhs, .. } => pending.extend([*lhs, *rhs]),
                    Expr::Unary { operand, .. } => pending.push(*operand),
                    _ => {}
                }
            }
        }
    }

    /// Qualifies referenced constants using the same rules as their uses.
    /// The active path prevents cycles from recursing during qualification;
    /// normal constant evaluation remains responsible for cycle diagnostics.
    pub(super) fn promotable_in(
        &self,
        body: &flux_hir::Body,
        types: &InferenceResult,
        expr: ExprId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        use crate::eval::Value;
        // A written annotation relates the value's own regions.
        if types.expr_regions.get(expr).is_some() || types.const_arg_regions.get(expr).is_some() {
            return None;
        }
        let ty = types.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        if types.reified.get(expr).is_some() {
            if matches!(body.exprs[expr], Expr::Closure { .. })
                && let TyKind::Closure(_, args) = ty.kind()
                && flux_ty::ClosureArgs::split(args).upvars == Ty::UNIT
            {
                return self.closure_pointer(ty).map(Value::Function);
            }
            if matches!(
                body.exprs[expr],
                Expr::Path(Res::Function(_) | Res::Assoc { .. })
            ) && let TyKind::FnDef(def) = ty.kind()
                && self.typed.sigs.regions.fns.get(def.function).is_some()
            {
                // Reification stores the address, even when the item's impl
                // declares lifetimes. Check the instantiated pointer separately.
                return Some(Value::Function(flux_ty::Instance {
                    function: def.function,
                    args: def.args,
                }));
            }
            return None;
        }
        // Array-to-slice coercion retains the same promoted allocation.
        // Other coercions may change the value's representation or call code.
        if let Some(&target) = types.unsizes.get(expr) {
            let array_slice = match (ty.kind(), target.kind()) {
                (TyKind::Ref(Mutability::Not, from), TyKind::Ref(Mutability::Not, to)) => {
                    matches!((from.kind(), to.kind()), (TyKind::Array(a, _), TyKind::Slice(b)) if a == b)
                }
                _ => false,
            };
            if !array_slice {
                return None;
            }
        }
        // Qualify the active value recursively: another enum variant's
        // payload does not run a destructor or expose interior mutability.
        // An explicit destructor or an interior-mutable root still forbids it.
        if !self.promotion_root_is_dropless_and_immutable(ty) {
            return None;
        }
        match &body.exprs[expr] {
            // An explicit cast can reify an item to exactly the same pointer
            // type as an implicit coercion. Keep the item's instance and
            // check its signature in check_promoted_functions.
            Expr::Cast { expr: inner, .. }
                if matches!(ty.kind(), TyKind::FnPtr(_))
                    && types.reified.get(*inner) == Some(&ty) =>
            {
                self.promotable_in(body, types, *inner, active)
            }
            // A function item is a zero-sized value. Its type, not its
            // storage, names the function selected by a callable coercion.
            Expr::Path(Res::Function(_)) if matches!(ty.kind(), TyKind::FnDef(def) if def.args.is_empty()) => {
                Some(Value::unit())
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
                let instance = types.consts.get(expr).copied().or(match res {
                    Res::Const(konst) => Some(flux_ty::ConstInstance {
                        konst: *konst,
                        args: &[],
                    }),
                    _ => None,
                })?;
                if !instance.args.is_empty() {
                    return None;
                }
                self.promotable_named_const(instance.konst, active)
            }
            Expr::Block {
                stmts,
                tail: Some(tail),
                ..
            } if body.lists[*stmts].is_empty() => self.promotable_in(body, types, *tail, active),
            Expr::Field { expr: base, .. }
                if types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let value = self.promotable_in(body, types, *base, active)?;
                let field = types.field_indices.get(expr).copied()? as usize;
                match value {
                    Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                        fields.get(field).cloned()
                    }
                    _ => None,
                }
            }
            Expr::Index { base, index }
                if matches!(
                    types.expr_types.get(*base).map(|ty| ty.kind()),
                    Some(TyKind::Array(..))
                ) && types.overloads.get(expr).is_none() =>
            {
                let Value::Aggregate(fields) = self.promotable_in(body, types, *base, active)?
                else {
                    return None;
                };
                let Value::Int { bits, .. } = self.promotable_in(body, types, *index, active)?
                else {
                    return None;
                };
                fields.get(usize::try_from(bits).ok()?).cloned()
            }
            Expr::Path(Res::Variant(strukt, index))
                if !matches!(ty.kind(), TyKind::FnDef(_))
                    && self.items.structs[*strukt]
                        .variant(*index)
                        .fields
                        .is_empty() =>
            {
                Some(Value::Variant {
                    strukt: *strukt,
                    index: *index,
                    fields: Default::default(),
                })
            }
            Expr::Path(Res::Struct(strukt))
                if self.items.structs[*strukt].variant(0).fields.is_empty() =>
            {
                Some(Value::unit())
            }
            Expr::Call { callee, args } => {
                let (strukt, index) = match body.exprs[*callee] {
                    Expr::Path(Res::Struct(id)) => (id, 0),
                    Expr::Path(Res::Variant(id, index)) => (id, index),
                    Expr::Path(Res::Function(_) | Res::Assoc { .. }) => {
                        let function = types.calls.get(*callee)?.function;
                        if self
                            .items
                            .lang_fns
                            .get(&Symbol::intern("raw_waker_vtable_new"))
                            != Some(&function)
                        {
                            return None;
                        }
                        // This core constructor only stores four function pointers.
                        // General const calls retain their existing promotion boundary.
                        let TyKind::Adt(adt, _) = ty.kind() else {
                            return None;
                        };
                        (adt.strukt, 0)
                    }
                    _ => return None,
                };
                let fields = body.lists[*args]
                    .iter()
                    .map(|&arg| self.promotable_in(body, types, arg, active))
                    .collect::<Option<Vec<_>>>()?;
                Some(self.promoted_aggregate(strukt, index, fields))
            }
            Expr::Record {
                target,
                fields,
                spread,
            } => {
                let (strukt, variant) = record_variant(*target, ty)?;
                if self.items.structs[strukt].is_union {
                    return None;
                }
                let count = self.items.structs[strukt].variant(variant).fields.len();
                let mut values = if let Some(base) = spread {
                    match self.promotable_in(body, types, *base, active)? {
                        Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                            fields.iter().cloned().map(Some).collect()
                        }
                        _ => return None,
                    }
                } else {
                    vec![None; count]
                };
                for &(name, value) in &body.lists[*fields] {
                    let index = self.struct_field(strukt, variant, name) as usize;
                    values[index] = Some(self.promotable_in(body, types, value, active)?);
                }
                Some(self.promoted_aggregate(
                    strukt,
                    variant,
                    values.into_iter().collect::<Option<Vec<_>>>()?,
                ))
            }
            Expr::Ref {
                mutable: false,
                expr: inner,
            } => {
                if let Some((id, path)) =
                    self.promotable_const_projection(body, types, *inner, active)
                {
                    return Some(if path.is_empty() {
                        Value::Static(id)
                    } else {
                        Value::StaticPart {
                            id,
                            path: path.into(),
                        }
                    });
                }
                Some(Value::Ref(std::sync::Arc::new(
                    self.promotable_in(body, types, *inner, active)?,
                )))
            }
            Expr::Literal(Literal::Float { text, .. }) => match self.promoted_float(*text, ty) {
                Constant::Float { bits, ty } => Some(Value::Float { bits, ty }),
                _ => unreachable!("float literal constant"),
            },
            Expr::Literal(Literal::Int { value, .. }) => Some(Value::Int {
                bits: Constant::int(*value as i128, ty.as_int()?).int_bits()?,
                ty: ty.as_int()?,
            }),
            Expr::Literal(Literal::Bool(b)) => Some(Value::Bool(*b)),
            Expr::Literal(Literal::Char(c)) => Some(Value::Int {
                bits: u128::from(*c),
                ty: IntTy::U32,
            }),
            Expr::Literal(literal @ (Literal::Str(_) | Literal::ByteStr(_))) => {
                Some(Value::Ref(std::sync::Arc::new(text_value(literal)?)))
            }
            Expr::Binary { op, lhs, rhs } if types.overloads.get(expr).is_none() => {
                // What would panic is left to run where it is written.
                let op = match op {
                    BinaryOp::Arith(op) => arithmetic_binop(*op),
                    BinaryOp::Cmp(op) => comparison_binop(*op),
                    BinaryOp::Logic(_) | BinaryOp::Assign(_) => return None,
                };
                let left = self.promotable_in(body, types, *lhs, active)?;
                let right = self.promotable_in(body, types, *rhs, active)?;
                let scalars = match (&left, &right) {
                    (Value::Float { ty: a, .. }, Value::Float { ty: b, .. }) => a == b,
                    (Value::Int { .. }, Value::Int { .. }) | (Value::Bool(_), Value::Bool(_)) => {
                        true
                    }
                    _ => false,
                };
                scalars
                    .then(|| crate::eval::binary(op, &left, &right).ok())
                    .flatten()
            }
            Expr::Cast { expr: inner, .. } => {
                let value = self.promotable_in(body, types, *inner, active)?;
                let bits = match value {
                    Value::Float { .. } | Value::Int { .. } | Value::Bool(_)
                        if let Some(value) = crate::eval::float_cast(&value, ty) =>
                    {
                        return Some(value);
                    }
                    Value::Int { bits, ty } => crate::eval::sign_extend(bits, ty) as u128,
                    Value::Bool(value) => u128::from(value),
                    _ => return None,
                };
                let ty = ty.scalar_int()?;
                Some(Value::Int {
                    bits: crate::eval::truncate(bits, ty),
                    ty,
                })
            }
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => match &body.exprs[*operand] {
                Expr::Literal(Literal::Float { text, .. }) => {
                    match self.promoted_float(*text, ty) {
                        Constant::Float { bits, ty } => Some(Value::Float {
                            bits: bits ^ (1u64 << (ty.bits() - 1)),
                            ty,
                        }),
                        _ => unreachable!("float literal constant"),
                    }
                }
                Expr::Literal(Literal::Int { value, .. }) => {
                    let int = ty.as_int()?;
                    Some(Value::Int {
                        bits: Constant::int((*value as i128).wrapping_neg(), int).int_bits()?,
                        ty: int,
                    })
                }
                _ if types.overloads.get(expr).is_some() => None,
                _ => match self.promotable_in(body, types, *operand, active)? {
                    Value::Float { bits, ty } => Some(Value::Float {
                        bits: bits ^ (1u64 << (ty.bits() - 1)),
                        ty,
                    }),
                    value @ Value::Int { ty, .. } => {
                        let zero = Value::Int { bits: 0, ty };
                        crate::eval::binary(BinOp::Sub, &zero, &value).ok()
                    }
                    _ => None,
                },
            },
            Expr::Unary {
                op: UnaryOp::Not,
                operand,
            } if types.overloads.get(expr).is_none() => {
                match self.promotable_in(body, types, *operand, active)? {
                    Value::Bool(value) => Some(Value::Bool(!value)),
                    Value::Int { bits, ty } => Some(Value::Int {
                        bits: crate::eval::truncate(!bits, ty),
                        ty,
                    }),
                    _ => None,
                }
            }
            Expr::Repeat { value, .. } => {
                ty.array_len()?;
                // Even a zero repeat evaluates its operand, so it must pass
                // the same pure-value qualification instead of discarding
                // effects or destructors.
                self.promotable_in(body, types, *value, active)?
                    .repeated(ty)
            }
            Expr::Closure {
                is_async: false, ..
            } if matches!(ty.kind(), TyKind::Closure(..))
                && types
                    .closures
                    .get(expr)
                    .is_some_and(|closure| closure.captures.is_empty()) =>
            {
                // Construction has no effects or borrowed environment. The
                // closure body still runs only when the promoted value is called.
                Some(Value::Aggregate(Default::default()))
            }
            Expr::Tuple(fields) | Expr::Array(fields) => {
                let values: Option<Vec<Value>> = body.lists[*fields]
                    .iter()
                    .map(|&f| self.promotable_in(body, types, f, active))
                    .collect();
                Some(Value::Aggregate(values?.into()))
            }
            _ => None,
        }
    }

    pub(super) fn promotable_named_const(
        &self,
        id: ConstId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        if active.len() >= 128 || active.contains(&id) {
            return None;
        }
        active.push(id);
        let value = match (self.hir.const_body(id), self.typed.consts.get(id)) {
            (Some((body, _)), Some(types)) => self.promotable_in(body, types, body.root, active),
            _ => self.promotable_imported_const(id, active),
        };
        active.pop();
        value
    }

    /// A decoded constant's evaluated value alone cannot qualify it for
    /// promotion. Require a straight-line initializer of literal construction
    /// and previously qualified constant operands.
    pub(super) fn promotable_imported_const(
        &self,
        id: ConstId,
        active: &mut Vec<ConstId>,
    ) -> Option<crate::eval::Value> {
        let imported = self.imported?;
        let body = imported.konst(id)?;
        let operand_ty = |operand: &Operand| match operand {
            Operand::Copy(place) | Operand::Move(place) => body.locals[place.local].ty,
            Operand::Const(constant) => constant.ty(),
        };
        let mut pure_operand = |operand: &Operand| match operand {
            Operand::Copy(place) | Operand::Move(place) => place.projection.is_empty(),
            Operand::Const(Constant::Item { id, args: [], .. }) => {
                self.promotable_named_const(*id, active).is_some()
            }
            Operand::Const(constant) => matches!(
                constant,
                Constant::Float { .. }
                    | Constant::Int { .. }
                    | Constant::Bool(_)
                    | Constant::Char(_)
                    | Constant::Unit
                    | Constant::CStr(_)
                    | Constant::Promoted { .. }
            ),
        };
        let mut block = Body::entry();
        // A linear chain cannot visit more blocks than the body contains.
        for _ in 0..body.blocks.len() {
            let data = body.blocks.get(block)?;
            for statement in &data.statements {
                let pure = match &statement.kind {
                    StatementKind::Assign(place, value) if place.projection.is_empty() => {
                        match value {
                            Rvalue::Use(operand) => pure_operand(operand),
                            Rvalue::Cast(operand, target)
                                if operand_ty(operand).as_int().is_some()
                                    && target.as_int().is_some() =>
                            {
                                pure_operand(operand)
                            }
                            Rvalue::Aggregate(
                                AggregateKind::Tuple
                                | AggregateKind::Array(_)
                                | AggregateKind::Struct(_)
                                | AggregateKind::Variant(_, _),
                                operands,
                            ) => operands.iter().all(&mut pure_operand),
                            _ => false,
                        }
                    }
                    StatementKind::StorageDead(_) => true,
                    _ => false,
                };
                if !pure {
                    return None;
                }
            }
            match data.terminator.kind {
                TerminatorKind::Goto(next) => block = next,
                TerminatorKind::Return => {
                    let sigs = &self.typed.sigs;
                    let value = imported
                        .mir()
                        .const_values
                        .get_checked(id, &[], self.items, sigs)
                        .ok()??;
                    let ty = *sigs.consts.get(id)?;
                    return self
                        .promotion_payload_is_immutable_and_dropless(ty, value)
                        .then(|| value.clone());
                }
                _ => return None,
            }
        }
        None
    }

    pub(super) fn promotion_root_is_dropless_and_immutable(&self, ty: Ty) -> bool {
        let TyKind::Adt(adt, _) = ty.kind() else {
            return true;
        };
        flux_solve::traits::drop_impl(self.items, &self.typed.sigs, adt.strukt).is_none()
            && !["cell", "ref_cell", "unsafe_cell"]
                .iter()
                .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
    }

    pub(super) fn promotion_payload_is_immutable_and_dropless(
        &self,
        ty: Ty,
        value: &crate::eval::Value,
    ) -> bool {
        use crate::eval::Value;
        use flux_solve::traits::{has_interior_mutability, needs_drop};

        let sigs = &self.typed.sigs;
        let ty = flux_solve::traits::normalize(self.items, sigs, &[], ty);
        if ty.has_params() || ty.has_aliases() || ty.has_error() {
            return false;
        }
        if !needs_drop(self.items, sigs, &[], ty) && !has_interior_mutability(self.items, sigs, ty)
        {
            return true;
        }
        if !self.promotion_root_is_dropless_and_immutable(ty) {
            return false;
        }
        let (types, values) = match (ty.kind(), value) {
            (
                TyKind::Adt(adt, _),
                Value::Variant {
                    strukt,
                    index,
                    fields,
                },
            ) if adt.strukt == *strukt => (flux_solve::variant_fields(sigs, ty, *index), fields),
            (TyKind::Array(element, _), Value::Aggregate(fields)) => {
                return fields
                    .iter()
                    .all(|field| self.promotion_payload_is_immutable_and_dropless(element, field));
            }
            (_, Value::Aggregate(fields)) => (flux_solve::fields(sigs, ty), fields),
            _ => return false,
        };
        types.is_some_and(|types| {
            types.len() == values.len()
                && types
                    .iter()
                    .zip(values.iter())
                    .all(|(&ty, value)| self.promotion_payload_is_immutable_and_dropless(ty, value))
        })
    }

    /// A shared borrow of a named constant retains its whole allocation,
    /// including root alignment and field offsets, rather than copying only
    /// the borrowed field into a new allocation.
    pub(super) fn promotable_const_projection(
        &self,
        body: &flux_hir::Body,
        types: &InferenceResult,
        expr: ExprId,
        active: &mut Vec<ConstId>,
    ) -> Option<(ConstId, Vec<crate::eval::StaticProjection>)> {
        use crate::eval::{StaticProjection, Value};
        match &body.exprs[expr] {
            Expr::Path(Res::Static(id)) if !self.items.consts[*id].is_static_mut() => {
                Some((*id, Vec::new()))
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
                let constant = types.consts.get(expr).copied().or(match res {
                    Res::Const(konst) => Some(flux_ty::ConstInstance {
                        konst: *konst,
                        args: &[],
                    }),
                    _ => None,
                })?;
                let ty = types.expr_types.get(expr).copied()?;
                if !constant.args.is_empty()
                    || ((self.needs_drop(ty)
                        || flux_solve::traits::has_interior_mutability(
                            self.items,
                            &self.typed.sigs,
                            ty,
                        ))
                        && self.promotable_in(body, types, expr, active).is_none())
                {
                    return None;
                }
                Some((constant.konst, Vec::new()))
            }
            Expr::Field { expr: base, .. }
                if types.field_derefs.get(expr).copied().unwrap_or(0) == 0 =>
            {
                let (id, mut path) =
                    self.promotable_const_projection(body, types, *base, active)?;
                path.push(StaticProjection::Field(
                    types.field_indices.get(expr).copied()?,
                ));
                Some((id, path))
            }
            Expr::Index { base, index } if types.overloads.get(expr).is_none() => {
                let TyKind::Array(_, length) = types.expr_types.get(*base)?.kind() else {
                    return None;
                };
                let Value::Int { bits, .. } = self.promotable_in(body, types, *index, active)?
                else {
                    return None;
                };
                let index = u64::try_from(bits).ok()?;
                if index >= length.as_usize()? {
                    return None;
                }
                let (id, mut path) =
                    self.promotable_const_projection(body, types, *base, active)?;
                path.push(StaticProjection::Index(index));
                Some((id, path))
            }
            _ => None,
        }
    }

    pub(super) fn promoted_float(&self, text: Symbol, ty: Ty) -> Constant {
        let ty = ty.as_float().expect("typed float literal");
        let bits = match ty {
            flux_ty::FloatTy::F32 => u64::from(
                text.as_str()
                    .parse::<f32>()
                    .expect("validated float")
                    .to_bits(),
            ),
            flux_ty::FloatTy::F64 => text
                .as_str()
                .parse::<f64>()
                .expect("validated float")
                .to_bits(),
        };
        Constant::Float { bits, ty }
    }

    /// Constructor identity and declaration field order are retained in the
    /// promoted allocation, including enum payloads and their discriminant.
    pub(super) fn promoted_aggregate(
        &self,
        strukt: StructId,
        index: u32,
        fields: Vec<crate::eval::Value>,
    ) -> crate::eval::Value {
        if self.items.structs[strukt].is_enum() {
            crate::eval::Value::Variant {
                strukt,
                index,
                fields: fields.into(),
            }
        } else {
            crate::eval::Value::Aggregate(fields.into())
        }
    }

    /// The constant path `expr`, resolved as `res`, names: with its
    /// owner's generic arguments if it has any.
    pub(super) fn const_of(&self, expr: ExprId, res: Res) -> Option<flux_ty::ConstInstance> {
        if let Some(&c) = self.types.consts.get(expr) {
            return Some(c);
        }
        match res {
            Res::Const(konst) => Some(flux_ty::ConstInstance { konst, args: &[] }),
            _ => None,
        }
    }

    pub(super) fn inline_parameters(&self) -> usize {
        let owner = match self.item {
            Item::Function(function, _) => ClosureOwner::Function(function),
            Item::Const(constant) => ClosureOwner::Const(constant),
            Item::Closure(owner, _, _) => owner,
        };
        crate::inline_consts::parameters(self.items, owner)
    }

    /// Registers a closed inline constant for evaluation in each instance.
    pub(super) fn closed_inline_constant(&mut self, expr: ExprId) -> Option<Operand> {
        if self.body.const_blocks.get(expr).is_none() || self.inline_root == Some(expr) {
            return None;
        }
        self.register_inline_constant(expr, self.inline_parameters())
    }

    /// The constant that a `const` operand of `asm!` gives, which is a
    /// constant of its own unless it names one.
    pub(super) fn assembly_constant(&mut self, expr: ExprId) -> Operand {
        let computed = match self.body.exprs[expr] {
            Expr::Literal(_) | Expr::Path(_) => false,
            Expr::Unary { operand, .. } => !matches!(self.body.exprs[operand], Expr::Literal(_)),
            _ => true,
        };
        let parameters = self.inline_parameters();
        (self.closed_inline_constant(expr))
            .or_else(|| {
                computed
                    .then(|| self.register_inline_constant(expr, parameters))
                    .flatten()
            })
            .unwrap_or_else(|| self.lower_operand(expr))
    }

    pub(super) fn register_inline_constant(
        &mut self,
        expr: ExprId,
        parameters: usize,
    ) -> Option<Operand> {
        let ty = self.own_ty(expr);
        let sig = flux_ty::FnSig {
            params: Box::default(),
            ret: ty,
        };
        let mut constant = build_body(
            self.hir,
            self.typed,
            self.body,
            self.source_map,
            self.types,
            &sig,
            self.item,
            self.imported,
            Some(expr),
        );
        // A promoted borrow's operand is the function's own arithmetic.
        constant.inherits_overflow_checks = !matches!(self.body.exprs[expr], Expr::Ref { .. });
        if !crate::inline_consts::closed(&constant, parameters)
            || !crate::inline_consts::borrowed_storage_supported(self.items, &self.typed.sigs, ty)
        {
            return None;
        }
        let index = self.inline_constants.len() as u32;
        self.inline_constants.push(constant);
        Some(Operand::Const(Constant::Inline { index, ty }))
    }
}
