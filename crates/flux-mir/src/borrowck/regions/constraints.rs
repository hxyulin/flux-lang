//! MIR body region constraint generation for statements, calls, and sinks.

use super::*;

impl<'a> Cx<'a> {
    /// The type and slots of `place`.
    pub(super) fn place_regions(&mut self, place: &Place) -> (Ty, Slots) {
        let body = self.body;
        let mut ty = body.locals[place.local].ty;
        let mut vars = self.local_vars(place.local);
        let mut variant = None;
        for &elem in place.projection.iter() {
            match (elem, ty.kind()) {
                (ProjectionElem::Deref, TyKind::Ref(_, inner)) => {
                    vars.remove(0);
                    ty = inner;
                }
                (ProjectionElem::Deref, TyKind::RawPtr(_, inner)) => ty = inner,
                // A `Box<T>`'s slots are its `T`'s.
                (ProjectionElem::BoxDeref, _) => {
                    ty = flux_solve::box_pointee(ty).unwrap_or(Ty::ERROR)
                }
                (
                    ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. },
                    TyKind::Array(elem, _) | TyKind::Slice(elem),
                ) => ty = elem,
                // Of the same elements: the same slots.
                (ProjectionElem::Subslice { from, to, .. }, TyKind::Array(elem, _)) => {
                    ty = Ty::array_of(elem, Ty::usize_value(u64::from(to.saturating_sub(from))))
                }
                (ProjectionElem::Subslice { .. }, TyKind::Slice(_)) => {}
                (ProjectionElem::Downcast(v), _) => {
                    variant = Some(v);
                    continue;
                }
                (ProjectionElem::Field(i), TyKind::Tuple(list)) => {
                    let start: u32 = list[..i as usize].iter().map(|&t| self.slots(t)).sum();
                    let field = list[i as usize];
                    let n = self.slots(field);
                    vars = Slots::from_slice(&vars[start as usize..(start + n) as usize]);
                    ty = field;
                }
                (ProjectionElem::Field(i), TyKind::Closure(_, args)) => {
                    let upvars = flux_ty::ClosureArgs::split(args).upvar_types();
                    let start: u32 = upvars[..i as usize].iter().map(|&t| self.slots(t)).sum();
                    let field = upvars[i as usize];
                    let n = self.slots(field);
                    vars = Slots::from_slice(&vars[start as usize..(start + n) as usize]);
                    ty = field;
                }
                (ProjectionElem::Field(i), TyKind::Adt(..)) => {
                    let (field, field_vars) = self.field_regions(ty, &vars, variant, i);
                    ty = field;
                    vars = field_vars;
                }
                _ => {
                    ty = Ty::ERROR;
                    vars = Slots::new();
                }
            }
            variant = None;
        }
        (ty, vars)
    }

    /// Relate unchanged prefix fields independently, then return only the
    /// terminal concrete/object occurrence rows. A borrowed prefix does not
    /// constrain an unrelated erased tail's object bound.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn object_tail_regions(
        &mut self,
        mut source: Ty,
        source_vars: &[Var],
        mut target: Ty,
        target_vars: &[Var],
        variance: Variance,
        category: Category,
        range: TextRange,
    ) -> Option<(Ty, Slots, Ty, Slots)> {
        flux_solve::object_unsize(self.sigs, source, target)?;
        let mut source_vars: Slots = source_vars.iter().copied().collect();
        let mut target_vars: Slots = target_vars.iter().copied().collect();
        for _ in 0..256 {
            if target.is_dyn() {
                return Some((source, source_vars, target, target_vars));
            }
            let fields = flux_solve::fields(self.sigs, target)?;
            let last = fields.len().checked_sub(1)?;
            for index in 0..last {
                let (from, from_vars) =
                    self.field_regions(source, &source_vars, None, index as u32);
                let (to, to_vars) = self.field_regions(target, &target_vars, None, index as u32);
                self.relate_types(from, &from_vars, to, &to_vars, variance, category, range);
            }
            let (from, from_vars) = self.field_regions(source, &source_vars, None, last as u32);
            let (to, to_vars) = self.field_regions(target, &target_vars, None, last as u32);
            source = from;
            target = to;
            source_vars = from_vars;
            target_vars = to_vars;
        }
        None
    }

    /// Field `field` (of variant `variant`) of a value of struct or enum
    /// type `ty` with slots `vars`: its type and slots.
    pub(super) fn field_regions(
        &mut self,
        ty: Ty,
        vars: &[Var],
        variant: Option<u32>,
        field: u32,
    ) -> (Ty, Slots) {
        let (field_ty, row) = self.represented_field_regions(ty, vars, variant, field);
        if let Some(row) = row {
            return (field_ty, row);
        }
        // A field flux cannot match: as long as all of the value.
        let fresh: Slots = (0..self.slots(field_ty)).map(|_| self.fresh()).collect();
        for &f in &fresh {
            for &v in vars {
                self.equate(f, v, Category::Boring, TextRange::default());
            }
        }
        (field_ty, fresh)
    }

    pub(super) fn represented_field_regions(
        &mut self,
        ty: Ty,
        vars: &[Var],
        variant: Option<u32>,
        field: u32,
    ) -> (Ty, Option<Slots>) {
        let TyKind::Adt(adt, args) = ty.kind() else {
            return (Ty::ERROR, None);
        };
        let sigs = self.sigs;
        let Some(field_ty) = flux_solve::variant_fields(sigs, ty, variant.unwrap_or(0))
            .and_then(|f| f.get(field as usize).copied())
        else {
            return (Ty::ERROR, None);
        };
        let field_ty = self.normalize(field_ty);
        let start = match sigs.variant_starts.get(adt.strukt) {
            Some(starts) => starts[variant.unwrap_or(0) as usize] as usize,
            None => 0,
        };
        let index = start + field as usize;
        let generic = sigs.structs[adt.strukt].get(index).copied();
        let table = sigs
            .regions
            .structs
            .get(adt.strukt)
            .and_then(|r| r.fields.get(index));
        let want = self.slots(field_ty);
        let lifetimes = self.items.structs[adt.strukt].generics.lifetimes.len();
        if let (Some(generic), Some(table)) = (generic, table) {
            // The arguments' slots, after the lifetimes.
            let mut arg_vars: SmallVec<[&[Var]; 4]> = SmallVec::new();
            let mut at = lifetimes;
            for &a in args {
                let n = self.slots(a) as usize;
                arg_vars.push(vars.get(at..at + n).unwrap_or(&[]));
                at += n;
            }
            let mut map = |r: Region| match r {
                Region::Static => Some(STATIC),
                Region::Param(i) => vars.get(i as usize).copied(),
                Region::Erased | Region::Late(_) => None,
            };
            let mut out = Slots::new();
            if self.inst(generic, table, &mut 0, &mut map, args, &arg_vars, &mut out)
                && out.len() == want as usize
            {
                return (field_ty, Some(out));
            }
        }
        (field_ty, None)
    }

    pub(super) fn operand_regions(&mut self, operand: &Operand) -> (Ty, Slots) {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => self.place_regions(place),
            // Constants hold no references flux makes, other than to
            // statics and C strings, which are `'static`.
            Operand::Const(c) => {
                let ty = c.ty();
                let n = self.slots(ty);
                // An empty array promotion has static storage. Without any
                // elements, their regions come from the use, including the
                // receiver's regions in an associated element type.
                if let crate::Constant::Promoted { index, .. } = c
                    && let TyKind::Ref(_, pointee) = ty.kind()
                    && let TyKind::Array(_, len) = pointee.kind()
                    && len.as_usize() == Some(0)
                    && matches!(
                        self.body.promoted.get(*index as usize),
                        Some(crate::eval::Value::Aggregate(fields)) if fields.is_empty()
                    )
                {
                    let mut regions: Slots = self.fresh_list(n).into_iter().collect();
                    regions[0] = STATIC;
                    return (ty, regions);
                }
                (ty, std::iter::repeat_n(STATIC, n as usize).collect())
            }
        }
    }

    /// The category of a constraint for a value going into `dest`. What
    /// goes into an opaque type is what its hidden type must outlive
    /// that counts, as rustc's errors have it.
    pub(super) fn category_into(&self, dest: &Place) -> Category {
        if dest.local == Body::RETURN && dest.projection.is_empty() && self.hidden.is_empty() {
            Category::Return
        } else {
            Category::Assignment
        }
    }

    /// The constraints of every statement and call.
    pub(super) fn generate(&mut self) {
        let body = self.body;
        let copy = flux_solve::traits::copy_trait_ref(self.items);
        for (block, data) in body.blocks.iter() {
            for statement in &data.statements {
                if let StatementKind::Assign(dest, rvalue) = &statement.kind {
                    self.assign(dest, rvalue, statement.range);
                    for op in rvalue.operands() {
                        self.copy_bound(copy, op, statement.range);
                    }
                }
            }
            let range = data.terminator.range;
            for op in data.terminator.kind.operands() {
                self.copy_bound(copy, op, range);
            }
            match &data.terminator.kind {
                TerminatorKind::Call {
                    func,
                    generic_args,
                    args,
                    dest,
                    ..
                } => self.call(
                    *func,
                    generic_args,
                    args,
                    dest,
                    range,
                    body.call_regions.get(block).map_or(&[], |r| &r[..]),
                    body.item_callees.get(block),
                ),
                TerminatorKind::CallIndirect {
                    callee, args, dest, ..
                } => {
                    let (ty, own) = self.operand_regions(callee);
                    if let TyKind::FnPtr(sig) = ty.kind()
                        && sig.regions.is_some()
                    {
                        let values: Vec<_> =
                            args.iter().map(|op| self.operand_regions(op)).collect();
                        let input_types: Vec<_> = values.iter().map(|(ty, _)| *ty).collect();
                        let inputs: Vec<_> = values.iter().map(|(_, vars)| vars.to_vec()).collect();
                        self.pointer_call(sig, &own, &input_types, &inputs, dest, range);
                    } else {
                        self.opaque_call(args, dest, range)
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn assign(&mut self, dest: &Place, rvalue: &Rvalue, range: TextRange) {
        let category = self.category_into(dest);
        let (dest_ty, dest_vars) = self.place_regions(dest);
        match rvalue {
            Rvalue::Use(Operand::Const(
                constant @ (crate::Constant::Item { id, args, .. }
                | crate::Constant::ItemRef { id, args, .. }),
            )) if dest.projection.is_empty()
                && let Some(written) = self.body.operand_type_args.get(dest.local) =>
            {
                if let Some((mut source, mut vars)) =
                    self.associated_const_value(*id, args, written, range)
                {
                    if matches!(constant, crate::Constant::ItemRef { .. }) {
                        // Only the allocation is static. The value inside it
                        // retains the lifetime arguments selected by the path.
                        source = Ty::new(TyKind::Ref(Mutability::Not, source));
                        vars.insert(0, STATIC);
                    }
                    self.relate_types(
                        source,
                        &vars,
                        dest_ty,
                        &dest_vars,
                        Variance::Covariant,
                        category,
                        range,
                    );
                } else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "associated constant lifetime arguments are not represented",
                    ));
                }
            }
            // A raw pointer holds no loan: a reference cast to one relates
            // only what they both point to, and other pointer casts
            // nothing.
            Rvalue::Cast(op, _) if dest_ty.is_pointer() => {
                let (op_ty, vars) = self.operand_regions(op);
                // Rust permits reinterpreting nested references through raw
                // pointers, but a direct trait-object pointer cast must retain
                // the object's lifetime bound, including after an earlier
                // reference-to-raw or supertrait coercion.
                if let (TyKind::RawPtr(_, source), TyKind::RawPtr(_, target)) =
                    (op_ty.kind(), dest_ty.kind())
                    && self.sigs.metadata(source) == flux_ty::Metadata::VTable
                    && self.sigs.metadata(target) == flux_ty::Metadata::VTable
                {
                    self.relate_types(
                        source,
                        &vars,
                        target,
                        &dest_vars,
                        Variance::Covariant,
                        category,
                        range,
                    );
                }
                if let (TyKind::Ref(_, a), TyKind::RawPtr(m, b)) = (op_ty.kind(), dest_ty.kind())
                    && vars.len() == dest_vars.len() + 1
                {
                    // An array's reference cast to its element's pointer
                    // becomes a pointer to the array first, and then relates
                    // the elements as values.
                    let variance = match m {
                        Mutability::Mut if a == b => Variance::Invariant,
                        _ => Variance::Covariant,
                    };
                    if a == b || matches!(a.kind(), TyKind::Array(elem, _) if elem == b) {
                        self.relate(b, &vars[1..], &dest_vars, variance, category, range);
                    }
                }
            }
            Rvalue::WithAddr(op, _) | Rvalue::Use(op) | Rvalue::Cast(op, _) => {
                if let Operand::Const(crate::Constant::FnItem(item)) = op
                    && let TyKind::FnDef(def) = item.kind()
                    && self.slots(*item) != 0
                {
                    if self
                        .item_instantiation(
                            def.function,
                            def.args,
                            None,
                            FunctionUse::Reification,
                            range,
                            ItemRegions::Stored(&dest_vars),
                        )
                        .is_none()
                    {
                        self.errors.push(Diagnostic::new(
                            range,
                            "function item argument regions are not represented",
                        ));
                    }
                    return;
                }
                if let TyKind::FnPtr(target) = dest_ty.kind() {
                    if let Operand::Const(crate::Constant::Fn { function, args, .. }) = op {
                        let written = dest
                            .projection
                            .is_empty()
                            .then(|| self.body.operand_type_args.get(dest.local))
                            .flatten();
                        let source = dest
                            .projection
                            .is_empty()
                            .then(|| self.body.item_reifications.get(dest.local).copied())
                            .flatten()
                            .map(|local| self.local_vars(local));
                        self.pointer_from_item(
                            *function,
                            args,
                            target,
                            &dest_vars,
                            written,
                            source.as_deref(),
                            range,
                        );
                        return;
                    }
                    let (source, own) = self.operand_regions(op);
                    if let TyKind::FnPtr(source) = source.kind()
                        && target.regions.is_some()
                        && source != target
                    {
                        self.pointer_subtype(source, &own, target, &dest_vars, range);
                        return;
                    }
                }
                let (source, vars) = self.operand_regions(op);
                self.relate_types(
                    source,
                    &vars,
                    dest_ty,
                    &dest_vars,
                    Variance::Covariant,
                    category,
                    range,
                );
            }
            // To a trait object, whose lifetime bound is the reference's
            // (or `'static` behind a raw pointer): what the value holds
            // must outlive it, as rustc's `T: 'a` for the unsizing.
            Rvalue::Unsize(op, to)
                if matches!(to.kind(), TyKind::Ref(_, p) | TyKind::RawPtr(_, p) if self.sigs.metadata(p) == flux_ty::Metadata::VTable)
                    || flux_solve::box_pointee(*to)
                        .or_else(|| flux_ty::shared_pointee(self.items, *to))
                        .or_else(|| flux_ty::nonnull_pointee(self.items, *to))
                        .or_else(|| flux_solve::pin_pointee(self.items, *to))
                        .is_some_and(|p| self.sigs.metadata(p) == flux_ty::Metadata::VTable) =>
            {
                let (op_ty, vars) = self.operand_regions(op);
                // Pin contributes no own region slots: its pointer field keeps
                // the exact reference/owned-pointer occurrence row. An explicit
                // object coercion may shorten that pointer's object bound.
                let op_ty = flux_solve::pin_pointer(self.items, op_ty).unwrap_or(op_ty);
                let dest_ty = flux_solve::pin_pointer(self.items, dest_ty).unwrap_or(dest_ty);
                let target_pointer = flux_solve::pin_pointer(self.items, *to).unwrap_or(*to);
                let to = &target_pointer;
                // The reference's own region relates; then the object's
                // bound is what the value holds must outlive (or, upcast,
                // what the object's bound must).
                let (pointee, inner, _bound) = match (op_ty.kind(), dest_ty.kind()) {
                    (TyKind::Ref(_, pointee), TyKind::Ref(..)) => {
                        if let (Some(&from), Some(&to)) = (vars.first(), dest_vars.first()) {
                            self.outlives(from, to, category, range);
                        }
                        (
                            pointee,
                            vars.get(1..).unwrap_or(&[]),
                            dest_vars.get(1).copied(),
                        )
                    }
                    (TyKind::Ref(_, pointee), TyKind::RawPtr(..)) => (
                        pointee,
                        vars.get(1..).unwrap_or(&[]),
                        dest_vars.first().copied(),
                    ),
                    (TyKind::RawPtr(_, pointee), _) => {
                        (pointee, &vars[..], dest_vars.first().copied())
                    }
                    // A box's slots are its value's.
                    _ if let Some(pointee) = flux_solve::box_pointee(op_ty)
                        .or_else(|| flux_ty::shared_pointee(self.items, op_ty))
                        .or_else(|| flux_ty::nonnull_pointee(self.items, op_ty)) =>
                    {
                        (pointee, &vars[..], dest_vars.first().copied())
                    }
                    _ => (op_ty, &[][..], None),
                };
                // The object's elided callable input references are fresh at
                // every call. Capturing one into the closure's environment
                // must therefore fail while the object is constructed.
                let object = match to.kind() {
                    TyKind::Ref(_, object) | TyKind::RawPtr(_, object) => Some(object),
                    _ => flux_solve::box_pointee(*to)
                        .or_else(|| flux_ty::shared_pointee(self.items, *to))
                        .or_else(|| flux_ty::nonnull_pointee(self.items, *to)),
                };
                let offset = usize::from(matches!(dest_ty.kind(), TyKind::Ref(..)));
                let target_rows = dest_vars.get(offset..).unwrap_or(&[]);
                let variance = if matches!(
                    op_ty.kind(),
                    TyKind::Ref(Mutability::Mut, _) | TyKind::RawPtr(Mutability::Mut, _)
                ) {
                    Variance::Invariant
                } else {
                    Variance::Covariant
                };
                let Some((pointee, inner_rows, object, object_rows)) = object.and_then(|object| {
                    self.object_tail_regions(
                        pointee,
                        inner,
                        object,
                        target_rows,
                        variance,
                        category,
                        range,
                    )
                }) else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "object tail lifetime rows are not represented at this coercion",
                    ));
                    return;
                };
                let inner = &inner_rows[..];
                let bound = object_rows.first().copied();
                let mut tail_dest_vars: Slots = dest_vars
                    .get(..offset)
                    .unwrap_or(&[])
                    .iter()
                    .copied()
                    .collect();
                tail_dest_vars.extend_from_slice(&object_rows);
                let dest_vars = tail_dest_vars;
                let mut callable_principal_checked = matches!(object.kind(), TyKind::Dynamic(d)
                    if flux_ty::objects::forwards_callable_input_binder(self.items, pointee, d));
                let object = Some(object);
                if !callable_principal_checked
                    && let Some(object) = object
                    && let TyKind::Dynamic(d) = object.kind()
                    && flux_ty::fn_trait_kind(self.items, d.trait_).is_some()
                    && let Some(&tuple) = d.args.first()
                {
                    let count = self.slots(tuple);
                    let before = self.vars;
                    let universal_count = self.universal.len();
                    let known_count = self.known_pairs.len();
                    let mut caller_source = pointee;
                    let mut callable_rows = inner;
                    while let TyKind::Ref(_, inner) = caller_source.kind() {
                        caller_source = inner;
                        callable_rows = &callable_rows[1..];
                    }
                    // The callable traits on references to an item forward
                    // inputs unchanged. Prove the item's own binder while
                    // keeping reference lifetimes on the stored object.
                    let function_item = matches!(caller_source.kind(), TyKind::FnDef(_));
                    let caller_callable = matches!(
                        caller_source.kind(),
                        TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_)
                    );
                    let universal_inputs = function_item || caller_callable;
                    let mut placeholders = Vec::new();
                    let mut output = None;
                    let signature = self.stored_callable_object_signature(d);
                    let inputs = if let Some(signature) = signature {
                        let Some(recipe) = signature.regions else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "callable object is missing its region recipe",
                            ));
                            return;
                        };
                        let offset =
                            usize::from(matches!(to.kind(), TyKind::Ref(..) | TyKind::RawPtr(..)))
                                + 1;
                        let Some(own) = dest_vars.get(offset..) else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "callable object region recipe does not match its occurrence",
                            ));
                            return;
                        };
                        placeholders = (0..recipe.bound)
                            .map(|i| {
                                if universal_inputs {
                                    self.new_universal(format!("'callable{i}"))
                                } else {
                                    let var = self.fresh();
                                    self.holes.insert(var);
                                    var
                                }
                            })
                            .collect();
                        let Some(rows) = self.instantiate_pointer(signature, own, &placeholders)
                        else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "callable object region recipe does not match its occurrence",
                            ));
                            return;
                        };
                        output = rows.last().cloned();
                        rows[..signature.params().len()]
                            .iter()
                            .flatten()
                            .copied()
                            .collect()
                    } else if universal_inputs {
                        placeholders = (0..count)
                            .map(|i| self.new_universal(format!("'callable{i}")))
                            .collect();
                        placeholders.clone()
                    } else {
                        self.fresh_list(count)
                    };
                    if !universal_inputs && d.callable.is_none() {
                        for &input in &inputs {
                            self.holes.insert(input);
                        }
                    }
                    let mut implied = Vec::new();
                    flux_ty::regions::implied_outlives(
                        self.items,
                        self.sigs,
                        tuple,
                        &inputs,
                        &mut implied,
                    );
                    let implied: Vec<_> = implied
                        .into_iter()
                        .filter_map(|relation| match relation {
                            Outlives::Region(a, b) => Some((a, b)),
                            _ => None,
                        })
                        .collect();
                    if universal_inputs {
                        self.add_known_input_regions(&implied);
                        self.close_known();
                    } else {
                        self.hole_pairs.extend(implied.iter().copied());
                    }
                    let callable = if function_item {
                        caller_source
                    } else {
                        pointee
                    };
                    match callable.kind() {
                        TyKind::Closure(id, list) => {
                            callable_principal_checked = true;
                            self.closure_goal(
                                id,
                                list,
                                Some(inner),
                                Some(&inputs),
                                output.as_deref(),
                                range,
                            )
                        }
                        TyKind::FnDef(def) => {
                            callable_principal_checked = true;
                            let regions = self.sigs.regions.fns.get(def.function);
                            if let Some(signature) = signature
                                && d.assoc_tys.iter().any(|&t| self.slots(t) != 0)
                            {
                                let offset = usize::from(matches!(
                                    to.kind(),
                                    TyKind::Ref(..) | TyKind::RawPtr(..)
                                )) + 1;
                                let own = &dest_vars[offset..];
                                self.pointer_from_item(
                                    def.function,
                                    def.args,
                                    signature,
                                    own,
                                    None,
                                    (!callable_rows.is_empty()).then_some(callable_rows),
                                    range,
                                );
                            } else if !regions.is_some_and(|r| {
                                r.owner == 0
                                    && r.callback_binder
                                        == flux_ty::regions::CallbackBinder::Independent
                            }) || def.args.iter().any(|&t| self.slots(t) != 0)
                                || d.assoc_tys.iter().any(|&t| self.slots(t) != 0)
                            {
                                self.errors.push(Diagnostic::new(range, "higher-ranked callable object function regions are not supported yet"));
                            } else {
                                let old = std::mem::replace(&mut self.call_range, range);
                                let input_types = match tuple.kind() {
                                    TyKind::Tuple(types) => types,
                                    _ => &[],
                                };
                                if self
                                    .function_output_typed(callable, input_types, &inputs)
                                    .is_none()
                                {
                                    self.errors.push(Diagnostic::new(range, "function item callback region metadata is not supported yet"));
                                }
                                self.call_range = old;
                            }
                        }
                        TyKind::FnPtr(sig) => {
                            callable_principal_checked = true;
                            if d.assoc_tys.iter().any(|&t| self.slots(t) != 0) {
                                self.errors.push(Diagnostic::new(
                                    range,
                                    "callable object pointer output regions are not supported yet",
                                ));
                            } else if sig.regions.is_some() {
                                let TyKind::Tuple(input_types) = tuple.kind() else {
                                    return;
                                };
                                let mut at = 0;
                                let mut rows = Vec::new();
                                for &ty in input_types {
                                    let n = self.slots(ty) as usize;
                                    rows.push(inputs.get(at..at + n).unwrap_or(&[]).to_vec());
                                    at += n;
                                }
                                if self
                                    .pointer_inputs(sig, inner, input_types, &rows, range)
                                    .is_none()
                                {
                                    self.errors.push(Diagnostic::new(range, "callable object pointer region metadata is not supported yet"));
                                }
                            }
                        }
                        TyKind::Dynamic(source) => {
                            let offset = usize::from(matches!(
                                to.kind(),
                                TyKind::Ref(..) | TyKind::RawPtr(..)
                            ));
                            self.convert_callable_object(
                                (source, inner),
                                (d, dest_vars.get(offset..).unwrap_or(&[])),
                                category,
                                range,
                            );
                        }
                        _ => {
                            callable_principal_checked = true;
                            let goal = flux_ty::Predicate {
                                self_ty: pointee,
                                trait_ref: flux_ty::TraitRef {
                                    trait_: d.trait_,
                                    name: d.name,
                                    args: d.args,
                                },
                            };
                            let rows = [inner.to_vec(), inputs.clone()];
                            self.prove(goal, &rows, &[], range, 0);
                            if d.assoc_tys.iter().any(|&ty| self.slots(ty) != 0) {
                                // The object's associated Output must equal
                                // the caller's Output, including its regions.
                                let actual =
                                    flux_ty::fn_trait(self.items, flux_ty::ClosureKind::FnOnce)
                                        .and_then(|trait_| {
                                            let alias = flux_solve::traits::alias_of(
                                                self.items,
                                                flux_ty::TraitRef {
                                                    trait_,
                                                    name: self.items.traits[trait_].name,
                                                    args: d.args,
                                                },
                                                pointee,
                                                flux_intern::Symbol::intern("Output"),
                                            );
                                            self.normalize_regions(alias, &rows, 0)
                                        });
                                if let Some((actual, expected)) = actual.zip(output.as_ref())
                                    && actual.len() == expected.len()
                                {
                                    for (&a, &b) in actual.iter().zip(expected) {
                                        self.equate(a, b, category, range);
                                    }
                                } else {
                                    self.errors.push(Diagnostic::new(
                                        range,
                                        "callable does not prove the object's output regions",
                                    ));
                                }
                            }
                        }
                    }
                    if universal_inputs
                        && !self.finish_pointer_proof(
                            before,
                            &placeholders,
                            &implied,
                            universal_count,
                            known_count,
                            range,
                        )
                    {
                        self.errors.push(Diagnostic::new(
                            range,
                            "callable is not general enough for this trait object",
                        ));
                    }
                }
                // Implementing an object's principal also requires the chosen
                // impl's lifetime contract (for example Any's T: 'static).
                // Builtin callable proofs above use fresh input-binder rows,
                // which are not physical fields in the destination object.
                // They have no chosen user impl whose lifetime contract needs
                // this ordinary principal proof (e.g. Any's T: 'static).
                if !pointee.is_dyn()
                    && !callable_principal_checked
                    && let Some(object) = object
                    && let TyKind::Dynamic(d) = object.kind()
                    && d.quantified.is_none()
                {
                    let mut rows = vec![inner.to_vec()];
                    let object_start = usize::from(matches!(dest_ty.kind(), TyKind::Ref(..)));
                    let owner_count = self.items.traits[d.trait_].generics.lifetimes.len();
                    let start = object_start + 1 + owner_count;
                    let mut at = start;
                    for &arg in d.args {
                        let count = self.slots(arg) as usize;
                        rows.push(dest_vars.get(at..at + count).unwrap_or(&[]).to_vec());
                        at += count;
                    }
                    // Supertrait Self: 'static constrains the erased payload,
                    // including closure environments and function-item args.
                    let static_self = flux_solve::objects::supertraits_of(self.items, d.trait_)
                        .into_iter().any(|owner| self.sigs.regions.traits.get(owner).is_some_and(|contract| {
                            contract.outlives.iter().any(|requirement| matches!(requirement,
                                Outlives::Type(ty, Region::Static) if matches!(ty.kind(), TyKind::Param(p) if p.index == 0)))
                        }));
                    if static_self {
                        self.stored_type_outlives(pointee, inner, STATIC, category, range);
                    }
                    self.prove(
                        flux_solve::traits::dyn_principal(pointee, d),
                        &rows,
                        dest_vars.get(object_start + 1..start).unwrap_or(&[]),
                        range,
                        0,
                    );
                }
                if let Some(object) = object
                    && let TyKind::Dynamic(d) = object.kind()
                    && flux_ty::fn_trait_kind(self.items, d.trait_).is_none()
                    && d.quantified.is_none()
                {
                    let offset = usize::from(matches!(dest_ty.kind(), TyKind::Ref(..)));
                    let object_vars = dest_vars.get(offset..).unwrap_or(&[]);
                    let mut rows = vec![inner.to_vec()];
                    let owner_count = self.items.traits[d.trait_].generics.lifetimes.len();
                    let mut at = 1 + owner_count;
                    for &arg in d.args {
                        let count = self.slots(arg) as usize;
                        let Some(row) = object_vars.get(at..at + count) else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "object argument region rows do not match",
                            ));
                            return;
                        };
                        rows.push(row.to_vec());
                        at += count;
                    }
                    if let TyKind::Dynamic(source) = pointee.kind() {
                        if source.trait_ != d.trait_
                            && (owner_count != 0 || d.args.iter().any(|&ty| self.slots(ty) != 0))
                        {
                            self.errors.push(Diagnostic::new(
                                range,
                                "inherited object argument regions are not supported yet",
                            ));
                        } else if source.trait_ == d.trait_ {
                            for index in 1..1 + owner_count {
                                if let (Some(&from), Some(&to)) =
                                    (inner.get(index), object_vars.get(index))
                                {
                                    self.outlives(from, to, category, range);
                                    self.outlives(to, from, category, range);
                                }
                            }
                            let mut from_at = 1 + owner_count;
                            for (i, (&from, &to)) in source.args.iter().zip(d.args).enumerate() {
                                let count = self.slots(from) as usize;
                                let Some(actual) = inner.get(from_at..from_at + count) else {
                                    self.errors.push(Diagnostic::new(
                                        range,
                                        "object argument region rows do not match",
                                    ));
                                    return;
                                };
                                self.relate_types(
                                    from,
                                    actual,
                                    to,
                                    &rows[i + 1],
                                    Variance::Invariant,
                                    category,
                                    range,
                                );
                                from_at += count;
                            }
                        }
                    }
                    let mut super_goals = None;
                    let owner_row = object_vars.get(1..1 + owner_count).unwrap_or(&[]);
                    for (owner, name) in flux_solve::objects::dyn_assoc(self.items, d.trait_) {
                        let Some(row) =
                            flux_ty::regions::object_associated_range(self.items, d, owner, name)
                                .and_then(|row| object_vars.get(row))
                        else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "object equality region rows do not match",
                            ));
                            return;
                        };
                        if row.is_empty() {
                            continue;
                        }
                        // The principal selection gives the impl and Self row;
                        // equality outputs must agree independently of the
                        // object's own lifetime bound.
                        let reference = flux_solve::traits::dyn_bounds(self.sigs, pointee, d)
                            .into_iter()
                            .find(|bound| bound.trait_ref.trait_ == owner)
                            .map(|bound| bound.trait_ref);
                        let Some(reference) = reference else {
                            continue;
                        };
                        if owner != d.trait_ && reference.args.iter().any(|&ty| self.slots(ty) != 0)
                        {
                            self.errors.push(Diagnostic::new(
                                range,
                                "inherited object argument regions are not supported yet",
                            ));
                            continue;
                        }
                        let alias =
                            flux_solve::traits::alias_of(self.items, reference, pointee, name);
                        let alias_rows = if owner == d.trait_ {
                            rows.clone()
                        } else {
                            std::iter::once(rows[0].clone())
                                .chain(reference.args.iter().map(|_| Vec::new()))
                                .collect()
                        };
                        let actual = if alias.owner_lifetimes == 0 {
                            self.normalize_regions(alias, &alias_rows, 0)
                        } else if owner == d.trait_ {
                            self.ordinary_projection_output(alias, owner_row, &alias_rows)
                        } else {
                            // The parent's lifetime arguments come from its
                            // declared edge, in the object's exact root row.
                            let goals = super_goals.get_or_insert_with(|| {
                                let root = ImplRegionGoal {
                                    predicate: flux_solve::traits::dyn_principal(pointee, d),
                                    vars: rows.clone(),
                                    lifetimes: owner_row.to_vec(),
                                    bound: Vec::new(),
                                };
                                let mut goals = Vec::new();
                                if !self.impl_super_goals(root, &mut goals, 0) {
                                    goals.clear();
                                }
                                goals
                            });
                            let mut candidates = goals
                                .iter()
                                .filter(|goal| goal.predicate.trait_ref.trait_ == owner);
                            candidates
                                .next()
                                .filter(|goal| {
                                    goal.predicate.trait_ref == reference
                                        && candidates.next().is_none()
                                })
                                .and_then(|goal| {
                                    self.ordinary_projection_output(
                                        alias,
                                        &goal.lifetimes,
                                        &goal.vars,
                                    )
                                })
                        };
                        let Some(actual) = actual else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "object equality input regions are not supported yet",
                            ));
                            continue;
                        };
                        if actual.len() != row.len() {
                            self.errors.push(Diagnostic::new(
                                range,
                                "object equality region rows do not match",
                            ));
                            continue;
                        }
                        for (a, &b) in actual.into_iter().zip(row) {
                            self.equate(a, b, category, range);
                        }
                    }
                }
                if let Some(object) = object
                    && let TyKind::Dynamic(d) = object.kind()
                    && d.quantified.is_some()
                {
                    let offset = usize::from(matches!(dest_ty.kind(), TyKind::Ref(..)));
                    self.unsize_quantified_object(
                        pointee,
                        inner,
                        d,
                        dest_vars.get(offset..).unwrap_or(&[]),
                        category,
                        range,
                    );
                }
                if let Some(bound) = bound {
                    // An existing object's argument rows are contracts, not
                    // its erased stored payload. Only its bound is shortened.
                    let stored = if pointee.is_dyn() {
                        inner.get(..1).unwrap_or(&[])
                    } else {
                        inner
                    };
                    if pointee.is_dyn() {
                        for &v in stored {
                            self.outlives(v, bound, category, range);
                        }
                    } else {
                        self.stored_type_outlives(pointee, stored, bound, category, range);
                    }
                }
            }
            Rvalue::Unsize(op, _) | Rvalue::Subslice { slice: op, .. } => {
                let (source, vars) = self.operand_regions(op);
                self.relate_types(
                    source,
                    &vars,
                    dest_ty,
                    &dest_vars,
                    Variance::Covariant,
                    category,
                    range,
                );
            }
            Rvalue::Repeat(op, _) => {
                let (_, vars) = self.operand_regions(op);
                let elem = dest_ty.sequence_elem().unwrap_or(Ty::ERROR);
                self.relate(
                    elem,
                    &vars,
                    &dest_vars,
                    Variance::Covariant,
                    category,
                    range,
                );
            }
            Rvalue::Ref {
                raw: true,
                mutability,
                place,
                ..
            } => {
                let (place_ty, place_vars) = self.place_regions(place);
                let variance = if *mutability == Mutability::Mut {
                    Variance::Invariant
                } else {
                    Variance::Covariant
                };
                self.relate(place_ty, &place_vars, &dest_vars, variance, category, range);
            }
            Rvalue::Ref {
                mutability, place, ..
            } => {
                let loan = self.fresh();
                self.loan_vars.push(loan);
                let (place_ty, place_vars) = self.place_regions(place);
                if let Some((&first, rest)) = dest_vars.split_first() {
                    self.outlives(loan, first, category, range);
                    // A trait object reborrowed mutably may shorten its
                    // lifetime bound, as rustc's unsizing coercion does
                    // (no other object can be written in its place).
                    let variance = match mutability {
                        Mutability::Mut if !place_ty.is_dyn() => Variance::Invariant,
                        _ => Variance::Covariant,
                    };
                    self.relate_types(
                        place_ty,
                        &place_vars,
                        match dest_ty.kind() {
                            TyKind::Ref(_, inner) => inner,
                            _ => place_ty,
                        },
                        rest,
                        variance,
                        category,
                        range,
                    );
                }
                self.reborrow(place, loan, range);
            }
            Rvalue::InlineAsm { inputs, .. } => {
                // Unsafe inout operands retain their declared type/region rows;
                // the machine value itself is opaque to the compiler.
                self.aggregate(
                    AggregateKind::Tuple,
                    inputs,
                    dest_ty,
                    &dest_vars,
                    category,
                    range,
                )
            }
            Rvalue::Aggregate(kind, ops) => {
                self.aggregate(*kind, ops, dest_ty, &dest_vars, category, range)
            }
            Rvalue::OffsetOf(..)
            | Rvalue::BinaryOp(..)
            | Rvalue::UnaryOp(..)
            | Rvalue::Discriminant(_)
            | Rvalue::DiscriminantForDrop(_)
            | Rvalue::Len { .. } => {}
        }
    }

    /// `&place` through references: each reference it goes through must
    /// outlive the new one, up to the first shared one, as rustc's
    /// reborrow constraints say.
    pub(super) fn reborrow(&mut self, place: &Place, loan: Var, range: TextRange) {
        for k in (0..place.projection.len()).rev() {
            if place.projection[k] != ProjectionElem::Deref {
                continue;
            }
            let prefix = Place {
                local: place.local,
                projection: place.projection.prefix(k),
            };
            let (ty, vars) = self.place_regions(&prefix);
            match ty.kind() {
                TyKind::Ref(m, _) => {
                    if let Some(&r) = vars.first() {
                        self.outlives(r, loan, Category::Boring, range);
                    }
                    if m == Mutability::Not {
                        return;
                    }
                }
                _ => return,
            }
        }
    }

    pub(super) fn aggregate(
        &mut self,
        kind: AggregateKind,
        ops: &[Operand],
        dest_ty: Ty,
        dest_vars: &[Var],
        category: Category,
        range: TextRange,
    ) {
        self.adt_obligations(dest_ty, dest_vars, range);
        match kind {
            AggregateKind::Union(_, index) => {
                if let Some(op) = ops.first() {
                    let (field_ty, field) = self.field_regions(dest_ty, dest_vars, None, index);
                    let (source, vars) = self.operand_regions(op);
                    self.relate_types(
                        source,
                        &vars,
                        field_ty,
                        &field,
                        Variance::Covariant,
                        category,
                        range,
                    );
                }
            }
            AggregateKind::Tuple => {
                let TyKind::Tuple(list) = dest_ty.kind() else {
                    return;
                };
                let mut at = 0;
                for (op, &t) in ops.iter().zip(list) {
                    let n = self.slots(t) as usize;
                    let (source, vars) = self.operand_regions(op);
                    let field = dest_vars.get(at..at + n).unwrap_or(&[]).to_vec();
                    self.relate_types(
                        source,
                        &vars,
                        t,
                        &field,
                        Variance::Covariant,
                        category,
                        range,
                    );
                    at += n;
                }
            }
            AggregateKind::Array(elem) => {
                for op in ops {
                    let (source, vars) = self.operand_regions(op);
                    self.relate_types(
                        source,
                        &vars,
                        elem,
                        dest_vars,
                        Variance::Covariant,
                        category,
                        range,
                    );
                }
            }
            AggregateKind::Struct(_) | AggregateKind::Variant(..) => {
                let variant = match kind {
                    AggregateKind::Variant(_, v) => Some(v),
                    _ => None,
                };
                for (i, op) in ops.iter().enumerate() {
                    let (field_ty, field) =
                        self.field_regions(dest_ty, dest_vars, variant, i as u32);
                    let (source, vars) = self.operand_regions(op);
                    self.relate_types(
                        source,
                        &vars,
                        field_ty,
                        &field,
                        Variance::Covariant,
                        category,
                        range,
                    );
                }
            }
            AggregateKind::Closure => {
                let TyKind::Closure(id, args) = dest_ty.kind() else {
                    return;
                };
                let upvars = flux_ty::ClosureArgs::split(args).upvar_types();
                let mut at = 0;
                for (op, &t) in ops.iter().zip(upvars) {
                    let n = self.slots(t) as usize;
                    let (source, vars) = self.operand_regions(op);
                    let field = dest_vars.get(at..at + n).unwrap_or(&[]).to_vec();
                    self.relate_types(
                        source,
                        &vars,
                        t,
                        &field,
                        Variance::Covariant,
                        category,
                        range,
                    );
                    at += n;
                }
                // What its body requires of what it captures.
                match self.requirements.get(&id) {
                    Some(required) => {
                        self.closure_type_requirements(
                            required,
                            args,
                            true,
                            |e| match e {
                                Ext::Static => Some(STATIC),
                                Ext::Parent(_, k) => Some(1 + k),
                                Ext::Upvar(k) => dest_vars.get(k as usize).copied(),
                                _ => None,
                            },
                            range,
                        );
                        for &(a, b, _) in &required.outlives {
                            let map = |e: Ext| match e {
                                Ext::Static => Some(STATIC),
                                Ext::Parent(_, k) => Some(1 + k),
                                Ext::Upvar(k) => dest_vars.get(k as usize).copied(),
                                _ => None,
                            };
                            if let (Some(a), Some(b)) = (map(a), map(b)) {
                                self.outlives(a, b, Category::Assignment, range);
                            }
                        }
                    }
                    None => {
                        // A body not checked: anything it captures may go
                        // into anything else.
                        for pair in dest_vars.windows(2) {
                            self.equate(pair[0], pair[1], Category::Boring, range);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn call(
        &mut self,
        func: flux_hir::FunctionId,
        generic_args: &[Ty],
        args: &[Operand],
        dest: &Place,
        range: TextRange,
        written: &[(u32, Box<[Region]>)],
        item: Option<&Place>,
    ) {
        let (items, sigs) = (self.items, self.sigs);
        if crate::fn_method_kind(items, func).is_some()
            && let Some(&self_ty) = generic_args.first()
            && let Some((sig, object)) = match self_ty.kind() {
                TyKind::FnPtr(sig) if sig.regions.is_some() => Some((sig, false)),
                TyKind::Dynamic(object) => self
                    .stored_callable_object_signature(object)
                    .map(|sig| (sig, true)),
                // Box's Fn-family impl forwards the call and result to its
                // payload. The box's region row is exactly the object's row.
                _ => match flux_solve::box_pointee(self_ty).map(Ty::kind) {
                    Some(TyKind::Dynamic(object)) => self
                        .stored_callable_object_signature(object)
                        .map(|sig| (sig, true)),
                    _ => None,
                },
            }
        {
            let Some(receiver) = args.first() else {
                return;
            };
            let (mut ty, mut own) = self.operand_regions(receiver);
            while let TyKind::Ref(_, inner) = ty.kind() {
                if own.is_empty() {
                    break;
                }
                own.remove(0);
                ty = inner;
            }
            if object {
                // The payload lifetime belongs to the object, not its callable
                // signature's free region captures.
                if own.is_empty() {
                    return;
                }
                own.remove(0);
            }
            let (tuple, flat) = args
                .get(1)
                .map(|arg| self.operand_regions(arg))
                .unwrap_or((Ty::UNIT, Slots::new()));
            let TyKind::Tuple(input_types) = tuple.kind() else {
                return;
            };
            let mut flat = flat.to_vec();
            let mut inputs = Vec::new();
            for &ty in input_types {
                let n = self.slots(ty) as usize;
                if n > flat.len() {
                    self.errors.push(Diagnostic::new(
                        range,
                        "function pointer input region metadata is not supported yet",
                    ));
                    return;
                }
                inputs.push(flat.drain(..n).collect());
            }
            return self.pointer_call(sig, &own, input_types, &inputs, dest, range);
        }
        // The `Fn`-family methods of closures, function items and
        // pointers, whose signatures flux does not track lifetimes in:
        // a closure's body says what it requires.
        if crate::fn_method_kind(items, func).is_some()
            && let Some(&self_ty) = generic_args.first()
            && matches!(
                self_ty.kind(),
                TyKind::Closure(..) | TyKind::FnDef(_) | TyKind::FnPtr(_)
            )
        {
            if let TyKind::Closure(id, _) = self_ty.kind()
                && let Some(required) = self.requirements.get(&id)
            {
                return self.closure_call(required, args, dest, range);
            }
            return self.opaque_call(args, dest, range);
        }
        // Closures passed on, which the callee may call: its bounds
        // say how, as they are proven below.
        let mut passed = Vec::new();
        self.call_inputs.clear();
        for op in args {
            let (ty, vars) = self.operand_regions(op);
            self.closures_in(ty, &vars, &mut 0, &mut passed);
            self.call_inputs.extend(vars);
        }
        self.proven_closures.clear();
        self.output_closures.clear();
        self.call_range = range;
        let Some(regions) = sigs.regions.fns.get(func) else {
            self.missing_trait_owner_regions(func, range);
            for (id, closure_args, upvars) in passed {
                self.passed_closure(id, closure_args, &upvars, args, dest, range, false);
            }
            return self.opaque_call(args, dest, range);
        };
        let sig = &sigs.fns[func];
        let Ok(selected) = self.selected_source_signature(func, range) else {
            return;
        };
        let (lifetimes, type_vars) = if let Some(item) = item {
            let (_, vars) = self.place_regions(item);
            let Some(inputs) = self.stored_item_inputs(func, generic_args, &vars) else {
                self.errors.push(Diagnostic::new(
                    range,
                    "function item argument rows do not match",
                ));
                return;
            };
            inputs
        } else {
            (
                self.fresh_list(regions.names.len() as u32),
                self.instantiated_type_vars(generic_args),
            )
        };
        // The type argument is fixed by the caller's spelling, even where
        // the callee's parameters/results alone would allow a shorter region.
        for (index, table) in written {
            let Some(vars) = type_vars.get(*index as usize) else {
                continue;
            };
            for (&var, region) in vars.iter().zip(table.iter()) {
                let declared = match *region {
                    Region::Static => Some(STATIC),
                    Region::Param(i) => Some(1 + i),
                    Region::Erased | Region::Late(_) => None,
                };
                if let Some(declared) = declared {
                    self.equate(var, declared, Category::CallArgument, range);
                }
            }
            self.require_written_type_wf(
                generic_args[*index as usize],
                vars,
                Category::CallArgument,
                range,
            );
        }
        let mut map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        if let Some((_, table)) = written
            .iter()
            .find(|(index, _)| *index == flux_ty::regions::IMPL_SELF_ARG)
        {
            self.impl_self_annotation(func, table, &mut map, generic_args, &type_vars, range);
        }
        if let Some((_, table)) = written
            .iter()
            .find(|(index, _)| *index == flux_ty::regions::FUNCTION_LIFETIMES_ARG)
        {
            let slots = flux_ty::regions::named_call_lifetimes(items, sigs, func).filter(|slots| {
                slots.len() == table.len()
                    && slots.iter().all(|&slot| (slot as usize) < lifetimes.len())
            });
            if let Some(slots) = slots {
                for (slot, region) in slots.into_iter().zip(table.iter()) {
                    let declared = match *region {
                        Region::Static => Some(STATIC),
                        Region::Param(i) => Some(1 + i),
                        _ => None,
                    };
                    if let Some(declared) = declared {
                        self.equate(
                            lifetimes[slot as usize],
                            declared,
                            Category::CallArgument,
                            range,
                        );
                    }
                }
            } else {
                self.errors.push(Diagnostic::new(
                    range,
                    "function lifetime arguments are not represented",
                ));
            }
        }
        // `<T as Tr<'a>>::f`: the trait's lifetimes, the first of `func`'s.
        if let Some((_, table)) = written
            .iter()
            .find(|(index, _)| *index == flux_ty::regions::TRAIT_LIFETIMES_ARG)
        {
            if regions.owner as usize != table.len() {
                self.errors.push(Diagnostic::new(
                    range,
                    "lifetime arguments of this trait are not supported yet",
                ));
            } else {
                for (&var, region) in lifetimes.iter().zip(table.iter()) {
                    let declared = match *region {
                        Region::Static => Some(STATIC),
                        Region::Param(i) => Some(1 + i),
                        Region::Erased | Region::Late(_) => None,
                    };
                    if let Some(declared) = declared {
                        self.equate(var, declared, Category::CallArgument, range);
                    }
                }
            }
        }
        let mut inputs: Vec<Var> = Vec::new();
        let mut unmatched_inputs: Vec<Var> = Vec::new();
        for (i, op) in args.iter().enumerate() {
            let (ty, actual) = self.operand_regions(op);
            if selected.is_some() && actual.len() != self.slots(self.normalize(ty)) as usize {
                self.errors.push(Diagnostic::new(
                    range,
                    "selected method argument region rows do not match",
                ));
                return;
            }
            inputs.extend(&actual);
            let (Some(&formal_ty), Some(table)) = (sig.params.get(i), regions.params.get(i)) else {
                continue;
            };
            let (formal_ty, table) = selected.as_ref().map_or((formal_ty, &**table), |selected| {
                (selected.params[i].ty, &*selected.params[i].regions)
            });
            let formal = self.instantiate_sig(formal_ty, table, &mut map, generic_args, &type_vars);
            let formal = if selected.is_some() {
                self.selected_value_shape(
                    formal_ty.subst(generic_args),
                    formal,
                    sig.params[i].subst(generic_args),
                    range,
                )
            } else {
                formal
            };
            if selected.is_some() && formal.is_none() {
                return;
            }
            match formal {
                Some(formal) => self.relate_types(
                    ty,
                    &actual,
                    formal_ty.subst(generic_args),
                    &formal,
                    Variance::Covariant,
                    Category::CallArgument,
                    range,
                ),
                None => unmatched_inputs.extend(&actual),
            }
        }
        let category = self.category_into(dest);
        let (dest_ty, dest_vars) = self.place_regions(dest);
        if selected.is_some() && dest_vars.len() != self.slots(self.normalize(dest_ty)) as usize {
            self.errors.push(Diagnostic::new(
                range,
                "selected method result region rows do not match",
            ));
            return;
        }
        let (ret, table) = selected
            .as_ref()
            .map_or((sig.ret, &*regions.ret), |selected| {
                (selected.ret.ty, &*selected.ret.regions)
            });
        let implementation = (ret.has_opaques()
            && matches!(items.functions[func].owner, Some(flux_hir::Owner::Trait(_))))
        .then(|| {
            let declaration = flux_ty::Instance {
                function: func,
                args: Ty::list(generic_args),
            };
            (
                declaration,
                flux_solve::traits::resolve_instance(items, sigs, declaration),
            )
        })
        .filter(|(_, implementation)| implementation.function != func);
        let (ret_ty, formal) = if let Some((declaration, implementation)) = implementation {
            let Some((ret_ty, formal)) = self.impl_opaque_call_result(
                declaration,
                implementation,
                (&lifetimes, &type_vars),
                args,
                range,
            ) else {
                self.errors.push(Diagnostic::new(
                    range,
                    "selected opaque result regions are not represented",
                ));
                return;
            };
            (ret_ty, Some(formal))
        } else {
            let ret_ty = ret.subst(generic_args);
            let formal = self.instantiate_sig(ret, table, &mut map, generic_args, &type_vars);
            let formal = if selected.is_some() {
                self.selected_value_shape(ret_ty, formal, sig.ret.subst(generic_args), range)
            } else {
                formal
            };
            (ret_ty, formal)
        };
        if selected.is_some() && formal.is_none() {
            return;
        }
        match formal {
            Some(formal) => self.relate_types(
                ret_ty,
                &formal,
                dest_ty,
                &dest_vars,
                Variance::Covariant,
                category,
                range,
            ),
            None => {
                // Whatever the inputs hold.
                for &d in &dest_vars {
                    for &i in &inputs {
                        self.outlives(i, d, category, range);
                    }
                }
            }
        }
        // A parameter flux cannot match may keep any input, and give it
        // to the result.
        for &a in &unmatched_inputs {
            for &b in inputs.iter().chain(&dest_vars) {
                self.equate(a, b, Category::Boring, range);
            }
        }
        self.signature_obligations(func, &lifetimes, generic_args, &type_vars, range);
        for (id, closure_args, upvars) in passed {
            self.passed_closure(id, closure_args, &upvars, args, dest, range, true);
        }
    }

    /// Written types must be well formed with the same regions used by the operand.
    pub(super) fn require_written_type_wf(
        &mut self,
        ty: Ty,
        vars: &[Var],
        category: Category,
        range: TextRange,
    ) {
        let mut implied = Vec::new();
        flux_ty::regions::implied_outlives_with_static(
            self.items,
            self.sigs,
            ty,
            vars,
            Some(STATIC),
            &mut implied,
        );
        for constraint in implied {
            match constraint {
                Outlives::Region(a, b) => self.outlives(a, b, category, range),
                Outlives::Type(t, b) => {
                    if !self.constrain_implied_projection(ty, vars, t, b, range) {
                        self.type_outlives(t, b, range);
                    }
                }
            }
        }
    }

    /// Preserve a projection occurrence when an explicit type spelling imposes
    /// reference well-formedness. The temporary Param namespace names local vars.
    pub(super) fn constrain_implied_projection(
        &mut self,
        ty: Ty,
        vars: &[Var],
        subject: Ty,
        target: Var,
        range: TextRange,
    ) -> bool {
        if !matches!(subject.kind(), TyKind::Alias(alias)
            if flux_ty::regions::has_projection_inputs(self.items, alias))
        {
            return false;
        }
        let rows: Vec<_> = vars.iter().map(|&var| Region::Param(var)).collect();
        let map = |region| match region {
            Region::Static => Some(STATIC),
            Region::Param(var) => Some(var),
            _ => None,
        };
        let occurrences =
            flux_ty::regions::type_projection_outlives(self.items, self.sigs, ty, &rows);
        let mut handled = false;
        for occurrence in occurrences
            .iter()
            .filter(|o| o.ty == subject && map(o.target) == Some(target))
        {
            let Some(row) = occurrence
                .regions
                .iter()
                .copied()
                .map(map)
                .collect::<Option<Vec<_>>>()
            else {
                return false;
            };
            let env = self.caller_region_goals();
            if !self.constrain_family_outlives(subject, &row, target, &env, range) {
                return false;
            }
            handled = true;
        }
        handled
    }

    /// `S::<'a>::f`: the self type of `func`'s `impl` block, instantiated
    /// for the call, is the written `table`'s, as rustc's user type
    /// annotation has it.
    pub(super) fn impl_self_annotation(
        &mut self,
        func: flux_hir::FunctionId,
        table: &[Region],
        map: &mut dyn FnMut(Region) -> Option<Var>,
        generic_args: &[Ty],
        type_vars: &[Vec<Var>],
        range: TextRange,
    ) {
        let (items, sigs) = (self.items, self.sigs);
        let vars = items.impl_of(func).and_then(|imp| {
            let self_ty = *sigs.impls.get(imp)?;
            let impl_regions = sigs.regions.impls.get(imp)?;
            // The block's lifetimes are the first of the function's.
            if sigs.regions.fns.get(func)?.owner as usize != impl_regions.names.len() {
                return None;
            }
            // The annotation describes the written Self, including any
            // projection inputs that disappear from its normalized output.
            let mut vars = Vec::new();
            flux_ty::regions::instantiate(
                items,
                self_ty,
                &impl_regions.self_ty,
                map,
                &|index| {
                    type_vars
                        .get(index as usize)
                        .map_or_else(Vec::new, |row| row.iter().copied().map(Some).collect())
                },
                &mut vars,
            );
            let self_ty = self_ty.subst(generic_args);
            let vars = vars.into_iter().collect::<Option<Vec<_>>>()?;
            (vars.len() == table.len() && vars.len() == flux_ty::regions::slots(items, self_ty))
                .then_some((self_ty, vars))
        });
        let Some((self_ty, vars)) = vars else {
            self.errors.push(Diagnostic::new(
                range,
                "lifetime arguments of this `impl` block's self type are not supported yet",
            ));
            return;
        };
        for (&var, region) in vars.iter().zip(table) {
            let declared = match *region {
                Region::Static => Some(STATIC),
                Region::Param(i) => Some(1 + i),
                Region::Erased | Region::Late(_) => None,
            };
            if let Some(declared) = declared {
                self.equate(var, declared, Category::CallArgument, range);
            }
        }
        self.require_written_type_wf(self_ty, &vars, Category::CallArgument, range);
    }

    pub(super) fn missing_trait_owner_regions(
        &mut self,
        func: flux_hir::FunctionId,
        range: TextRange,
    ) {
        if matches!(
            self.items.functions[func].owner,
            Some(flux_hir::Owner::Trait(_))
        ) {
            self.errors.push(Diagnostic::new(
                range,
                "trait method owner region metadata is not supported yet",
            ));
        }
    }

    /// Enforces the complete signature contract for both direct calls and
    /// function items used through callable bounds. Type selection erases
    /// regions, so owner and function predicates must also constrain the
    /// instantiated argument slots before their output can escape.
    pub(super) fn signature_obligations(
        &mut self,
        func: flux_hir::FunctionId,
        lifetimes: &[Var],
        generic_args: &[Ty],
        type_vars: &[Vec<Var>],
        range: TextRange,
    ) {
        self.signature_obligations_for(
            func,
            lifetimes,
            generic_args,
            type_vars,
            range,
            FunctionUse::Call,
        );
    }

    pub(super) fn signature_obligations_for(
        &mut self,
        func: flux_hir::FunctionId,
        lifetimes: &[Var],
        generic_args: &[Ty],
        type_vars: &[Vec<Var>],
        range: TextRange,
        use_: FunctionUse,
    ) {
        let (items, sigs) = (self.items, self.sigs);
        let Some(regions) = sigs.regions.fns.get(func) else {
            self.missing_trait_owner_regions(func, range);
            return;
        };
        let map = |r: Region| match r {
            Region::Static => Some(STATIC),
            Region::Param(i) => lifetimes.get(i as usize).copied(),
            Region::Erased | Region::Late(_) => None,
        };
        // Even zero-sized operations can form a bounded ADT as a written type
        // argument without ever materializing a value of that type.
        // These rows describe normalized arguments, as in instantiate_sig.
        for (&ty, vars) in generic_args.iter().zip(type_vars) {
            self.adt_obligations(self.normalize(ty), vars, range);
        }
        // A ParamSet input gives the function extra implied bounds. Check
        // the same nominal trait requirements at each use of its signature.
        for (&ty, table) in sigs.fns[func].params.iter().zip(&regions.params) {
            if self.is_bevy_param_set(ty) {
                let Some(vars) =
                    self.instantiate_sig(ty, table, &mut { map }, generic_args, type_vars)
                else {
                    self.errors.push(Diagnostic::new(
                        range,
                        "ParamSet input lifetime requirements are not represented",
                    ));
                    continue;
                };
                self.adt_obligations(self.normalize(ty.subst(generic_args)), &vars, range);
            }
        }
        let projection_occurrences =
            flux_ty::regions::signature_projection_outlives(items, sigs, func);
        if !regions.projection_bounds.is_empty() {
            let env = self.caller_region_goals();
            if !self.prove_projection_bounds(
                &regions.projection_bounds,
                lifetimes,
                generic_args,
                type_vars,
                &env,
                range,
            ) {
                self.errors.push(Diagnostic::new(
                    range,
                    "associated output outlives inputs are not represented",
                ));
            }
        }
        // The callee's bounds, and what its types imply.
        let owner = items.functions[func].owner;
        let inherent_bounds = match owner {
            Some(flux_hir::Owner::Impl(imp)) if items.impls[imp].trait_ref.is_none() => {
                sigs.regions.impls.get(imp).map_or(&[][..], |r| &*r.bounds)
            }
            _ => &[],
        };
        for p in regions.outlives.iter() {
            match *p {
                Outlives::Region(a, b) => {
                    // The target controls the well-formedness of independently
                    // borrowed inputs. The item's fixed owner still has to
                    // satisfy its own lifetime bounds at reification.
                    if use_ == FunctionUse::Reification
                        && !regions.has_bounds
                        && !inherent_bounds.contains(p)
                    {
                        continue;
                    }
                    if let (Some(a), Some(b)) = (map(a), map(b)) {
                        self.outlives(a, b, Category::CallArgument, range);
                    }
                }
                Outlives::Type(t, b) => {
                    let mut handled = false;
                    for occurrence in projection_occurrences
                        .iter()
                        .filter(|o| o.ty == t && o.target == b)
                    {
                        handled = true;
                        let Some(target) = map(b) else { continue };
                        let Some(vars) = self.instantiate_sig(
                            t,
                            &occurrence.regions,
                            &mut |region| map(region),
                            generic_args,
                            type_vars,
                        ) else {
                            self.errors.push(Diagnostic::new(
                                range,
                                "associated output outlives inputs are not represented",
                            ));
                            continue;
                        };
                        let instance = self.normalize(t.subst(generic_args));
                        if matches!(instance.kind(), TyKind::Alias(alias)
                            if flux_ty::regions::has_projection_inputs(items, alias))
                        {
                            let env = self.caller_region_goals();
                            if !self.constrain_family_outlives(instance, &vars, target, &env, range)
                            {
                                self.type_outlives(instance, target, range);
                            }
                        } else {
                            self.stored_type_outlives(
                                instance,
                                &vars,
                                target,
                                Category::CallArgument,
                                range,
                            );
                        }
                    }
                    if handled {
                        continue;
                    }
                    let Some(b) = map(b) else { continue };
                    let substituted = t.subst(generic_args);
                    let instance = self.normalize(substituted);
                    if let TyKind::Param(p) = t.kind()
                        && let Some(vars) = type_vars.get(p.index as usize)
                    {
                        let components =
                            flux_ty::regions::outlives_type_components(items, sigs, instance);
                        // An erased check cannot reconstruct the row of a
                        // hidden projected field whose selected type has slots.
                        if instance.has_aliases()
                            || instance.has_opaques()
                            || components.iter().any(|&component| {
                                if let TyKind::Alias(alias) = component.kind()
                                    && flux_ty::regions::has_projection_inputs(items, alias)
                                {
                                    return true;
                                }
                                let selected = self.normalize(component);
                                selected != component && self.slots(selected) != 0
                            })
                        {
                            self.stored_type_outlives(
                                instance,
                                vars,
                                b,
                                Category::CallArgument,
                                range,
                            );
                            continue;
                        }
                        // Fixed lifetime arguments control calls. Only type
                        // arguments contribute to the item's outlives bound.
                        let fixed = match instance.kind() {
                            TyKind::FnDef(def) => def.fixed_region_count(),
                            _ => 0,
                        };
                        for &var in vars.iter().skip(fixed) {
                            self.outlives(var, b, Category::CallArgument, range);
                        }
                        self.type_outlives_components(components, b, range);
                        continue;
                    }
                    // A projection with no declared inputs can acquire
                    // occurrence regions through type substitution or
                    // normalization, such as Index::Output forwarding
                    // to SliceIndex::Output.
                    if matches!(t.kind(), TyKind::Alias(alias)
                            if !flux_ty::regions::has_projection_inputs(items, alias))
                    {
                        if matches!(instance.kind(), TyKind::Alias(alias)
                            if flux_ty::regions::has_projection_inputs(items, alias))
                            && let Some(row) =
                                self.instantiate_sig(t, &[], &mut |_| None, generic_args, type_vars)
                            && row.len() == self.slots(instance) as usize
                        {
                            let env = self.caller_region_goals();
                            if self.constrain_family_outlives(instance, &row, b, &env, range) {
                                continue;
                            }
                        }
                        // A selected value can contain references even when
                        // the declaration's projection had no lifetime slots.
                        if substituted != instance && self.slots(instance) != 0 {
                            match self.instantiate_sig(
                                t,
                                &[],
                                &mut |_| None,
                                generic_args,
                                type_vars,
                            ) {
                                Some(row) if row.len() == self.slots(instance) as usize => {
                                    self.stored_type_outlives(
                                        instance,
                                        &row,
                                        b,
                                        Category::CallArgument,
                                        range,
                                    );
                                }
                                _ => self.errors.push(Diagnostic::new(
                                    range,
                                    "associated output outlives inputs are not represented",
                                )),
                            }
                            continue;
                        }
                    }
                    self.type_outlives(instance, b, range);
                }
            }
        }
        // Its trait bounds (`Self: Tr` first, for a trait's method), as
        // the `impl` blocks for the call's types meet them, and what they
        // say associated types are.
        let block = match owner {
            Some(flux_hir::Owner::Impl(imp)) => sigs.regions.impls.get(imp).map(|r| (imp, r)),
            _ => None,
        };
        let owner_schema = match owner {
            Some(flux_hir::Owner::Trait(trait_)) => {
                flux_ty::regions::trait_bound_regions(items, sigs, trait_)
            }
            _ => None,
        };
        let mut owner_declared = Vec::new();
        let mut bounds: Vec<(flux_ty::Predicate, &[Region], TraitRefRegions)> = Vec::new();
        match (owner, block) {
            (Some(flux_hir::Owner::Trait(t)), _) => {
                let list = flux_solve::traits::owner_predicates(items, sigs, owner);
                let expected = flux_solve::traits::trait_self_predicate(items, t);
                let metadata = sigs.regions.traits.get(t);
                let count = expected.trait_ref.args.len();
                // This prefix belongs to the trait declaration, not to the
                // selected impl's binder. Param tables expand through the
                // very same type_vars as the inputs and output of this call.
                let valid = metadata.is_some_and(|r| {
                    r.names.len() == items.traits[t].generics.lifetimes.len()
                        && r.names.len() == regions.owner as usize
                        && regions.names.get(..regions.owner as usize) == Some(&r.names[..])
                }) && regions.owner as usize <= regions.names.len()
                    && lifetimes.len() == regions.names.len()
                    && list.first() == Some(&expected)
                    && generic_args.len() > count
                    && type_vars.len() == generic_args.len()
                    && generic_args
                        .iter()
                        .zip(type_vars)
                        .take(count + 1)
                        .all(|(&t, v)| {
                            let value = self.normalize(t);
                            v.len() == self.slots(value) as usize
                        });
                if !valid {
                    self.errors.push(Diagnostic::new(
                        range,
                        "trait method owner region metadata is not supported yet",
                    ));
                } else {
                    bounds.push((
                        expected,
                        &[],
                        TraitRefRegions {
                            associated_inputs: Box::default(),
                            bound: 0,
                            lifetimes: (0..regions.owner).map(Region::Param).collect(),
                            // One table per declared type argument, even when
                            // its substituted type contributes multiple slots.
                            args: vec![Box::default(); count].into(),
                        },
                    ));
                }
                if let Some((selfs, traits, equalities)) = &owner_schema {
                    if selfs.len() != list.len() - 1
                        || traits.len() != list.len() - 1
                        || equalities.len() != sigs.traits[t].header_projections.len()
                    {
                        self.errors.push(Diagnostic::new(
                            range,
                            "trait method owner region tables do not match",
                        ));
                    } else {
                        for ((&predicate, row), contract) in
                            list.iter().skip(1).zip(selfs).zip(traits)
                        {
                            bounds.push((predicate, row, contract.clone()));
                        }
                        owner_declared.extend(
                            sigs.traits[t]
                                .header_projections
                                .iter()
                                .copied()
                                .zip(equalities.iter().cloned()),
                        );
                    }
                } else if list.len() > 1 || !sigs.traits[t].header_projections.is_empty() {
                    self.errors.push(Diagnostic::new(
                        range,
                        "trait method owner region tables cannot be resolved",
                    ));
                }
            }
            (Some(flux_hir::Owner::Impl(_)), Some((imp, r))) => {
                let list = sigs.impl_predicates.get(imp).map_or(&[][..], |p| p);
                for (k, &p) in list.iter().enumerate() {
                    bounds.push((
                        p,
                        r.bound_selfs.get(k).map_or(&[][..], |t| t),
                        r.bound_traits.get(k).cloned().unwrap_or_default(),
                    ));
                }
            }
            _ => {
                for p in flux_solve::traits::owner_predicates(items, sigs, owner) {
                    bounds.push((p, &[], TraitRefRegions::default()));
                }
            }
        }
        let own = sigs.fn_predicates.get(func).map_or(&[][..], |p| p);
        for (k, &p) in own.iter().enumerate() {
            bounds.push((
                p,
                regions.bound_selfs.get(k).map_or(&[][..], |t| t),
                regions.bound_traits.get(k).cloned().unwrap_or_default(),
            ));
        }
        let mut declared: Vec<(flux_ty::traits::Projection, &[Region])> = Vec::new();
        declared.extend(
            owner_declared
                .iter()
                .map(|(projection, row)| (*projection, row.as_ref())),
        );
        if let Some((imp, r)) = block {
            let list = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
            declared.extend(
                list.iter()
                    .copied()
                    .zip(r.projections.iter().map(|t| &t[..])),
            );
        }
        let list = sigs.fn_projections.get(func).map_or(&[][..], |p| p);
        declared.extend(
            list.iter()
                .copied()
                .zip(regions.projections.iter().map(|t| &t[..])),
        );
        let own_projections = sigs
            .fn_projections
            .get(func)
            .map_or(&[][..], |projections| projections);
        if !self.callable_outputs_complete(
            &items.functions[func].generics,
            own,
            own_projections,
            range,
        ) {
            return;
        }
        if let Some((owner, _)) = block {
            let predicates = sigs
                .impl_predicates
                .get(owner)
                .map_or(&[][..], |predicates| predicates);
            let projections = sigs
                .impl_projections
                .get(owner)
                .map_or(&[][..], |projections| projections);
            if !self.callable_outputs_complete(
                &items.impls[owner].generics,
                predicates,
                projections,
                range,
            ) {
                return;
            }
        }
        let previous = std::mem::replace(
            &mut self.call_projections,
            declared.iter().map(|&(p, t)| (p, t.into())).collect(),
        );
        if !self.callable_bound_inputs_unambiguous(func, &bounds, range) {
            self.call_projections = previous;
            return;
        }
        for (p, table, trait_regions) in &bounds {
            self.prove_bound(
                *p,
                table,
                trait_regions,
                lifetimes,
                generic_args,
                type_vars,
                range,
                0,
            );
        }
        if let Some((_, block)) = block
            && !block.projection_bounds.is_empty()
        {
            let env = self.caller_region_goals();
            if !self.prove_projection_bounds(
                &block.projection_bounds,
                lifetimes,
                generic_args,
                type_vars,
                &env,
                range,
            ) {
                self.errors.push(Diagnostic::new(
                    range,
                    "impl associated output outlives condition cannot be proved",
                ));
            }
        }
        self.call_projections = previous;
        let mut inputs = vec![None; owner_declared.len()];
        if let Some((imp, _)) = block {
            let projections = sigs.impl_projections.get(imp).map_or(&[][..], |p| p);
            for index in 0..projections.len() {
                inputs.push(self.declared_projection_input(
                    &items.impls[imp].generics,
                    projections,
                    index,
                    &bounds,
                    range,
                ));
            }
        }
        let function_bounds = &bounds[bounds.len() - own.len()..];
        for index in 0..own_projections.len() {
            inputs.push(self.declared_projection_input(
                &items.functions[func].generics,
                own_projections,
                index,
                function_bounds,
                range,
            ));
        }
        for ((p, table), input) in declared.into_iter().zip(inputs) {
            self.prove_projection(
                p,
                table,
                input.as_ref(),
                lifetimes,
                generic_args,
                type_vars,
                range,
            );
        }
    }

    /// A copy of a value needs its type to be `Copy` for its lifetimes too
    /// (`impl Copy for X<'static>`), as rustc proves at each copy.
    pub(super) fn copy_bound(
        &mut self,
        copy: Option<flux_ty::TraitRef>,
        op: &Operand,
        range: TextRange,
    ) {
        let (Some(copy), Operand::Copy(place)) = (copy, op) else {
            return;
        };
        // rustc moves temporaries rather than copying them.
        if place.projection.is_empty() && self.body.locals[place.local].kind.is_temp() {
            return;
        }
        if self.slots(self.body.place_ty(place, self.sigs)) == 0 {
            return;
        }
        let (ty, vars) = self.place_regions(place);
        self.copied(copy, ty, &vars, range);
    }

    /// Proves `copy` for each struct or enum in a value of type `ty`: other
    /// types are `Copy` where their parts are.
    pub(super) fn copied(
        &mut self,
        copy: flux_ty::TraitRef,
        ty: Ty,
        vars: &[Var],
        range: TextRange,
    ) {
        match ty.kind() {
            TyKind::Array(elem, _) => self.copied(copy, elem, vars, range),
            TyKind::Closure(_, args) => {
                self.copied(copy, flux_ty::ClosureArgs::split(args).upvars, vars, range)
            }
            TyKind::Tuple(list) => {
                let mut at = 0;
                for &elem in list {
                    let end = at + self.slots(elem) as usize;
                    self.copied(copy, elem, vars.get(at..end).unwrap_or(&[]), range);
                    at = end;
                }
            }
            TyKind::Adt(..) if !vars.is_empty() => {
                self.proving = Category::Boring;
                self.prove(copy.with_self(ty), &[vars.to_vec()], &[], range, 0);
                self.proving = Category::CallArgument;
            }
            _ => {}
        }
    }

    /// A call whose signature's lifetimes flux does not know: anything
    /// in its inputs may go into its result, and into whatever is behind
    /// a `&mut` in them, except a reference into what it points to.
    pub(super) fn opaque_call(&mut self, args: &[Operand], dest: &Place, range: TextRange) {
        let mut inputs = Vec::new();
        let mut sinks = Vec::new();
        for op in args {
            let (ty, vars) = self.operand_regions(op);
            let mut next = 0;
            self.sinks(ty, &vars, &mut next, false, &mut Vec::new(), &mut sinks);
            inputs.extend(vars);
        }
        let category = self.category_into(dest);
        let (_, dest_vars) = self.place_regions(dest);
        for &d in &dest_vars {
            for &i in &inputs {
                self.outlives(i, d, category, range);
            }
        }
        for (s, enclosing) in &sinks {
            for &i in &inputs {
                if !enclosing.contains(&i) {
                    self.outlives(i, *s, Category::CallArgument, range);
                }
            }
        }
    }

    /// The slots of `ty` (with slots `vars`) behind a `&mut`, `*mut`, or
    /// interior-mutability wrapper, into `out`, each with the references it is
    /// behind (`enclosing`). Traverses in canonical `slot_parts` order so
    /// `dyn`/`FnPtr`/`FnDef`/`Alias` never misalign subsequent slots.
    pub(super) fn sinks(
        &mut self,
        ty: Ty,
        vars: &[Var],
        next: &mut usize,
        behind_mut: bool,
        enclosing: &mut Vec<Var>,
        out: &mut Vec<(Var, Vec<Var>)>,
    ) {
        let slot = |next: &mut usize, enclosing: &[Var], out: &mut Vec<(Var, Vec<Var>)>| {
            let v = vars.get(*next).copied();
            if behind_mut && let Some(v) = v {
                out.push((v, enclosing.to_vec()));
            }
            *next += 1;
            v
        };
        match ty.kind() {
            TyKind::Ref(m, inner) => {
                let own = slot(next, enclosing, out);
                let behind = behind_mut || m == Mutability::Mut;
                enclosing.extend(own);
                self.sinks(inner, vars, next, behind, enclosing, out);
                if own.is_some() {
                    enclosing.pop();
                }
            }
            TyKind::RawPtr(m, t) => self.sinks(
                t,
                vars,
                next,
                behind_mut || m == Mutability::Mut,
                enclosing,
                out,
            ),
            TyKind::Adt(adt, list) => {
                for _ in 0..self.items.structs[adt.strukt].generics.lifetimes.len() {
                    slot(next, enclosing, out);
                }
                let behind = behind_mut
                    || flux_solve::is_lang_struct(self.items, adt.strukt, "unsafe_cell")
                    || flux_solve::is_lang_struct(self.items, adt.strukt, "cell")
                    || flux_solve::is_lang_struct(self.items, adt.strukt, "ref_cell");
                for &t in list {
                    self.sinks(t, vars, next, behind, enclosing, out);
                }
            }
            _ => {
                flux_ty::regions::slot_parts(self.items, ty, |part| match part {
                    flux_ty::regions::SlotPart::Own(count) => {
                        for _ in 0..count {
                            slot(next, enclosing, out);
                        }
                    }
                    flux_ty::regions::SlotPart::Type(inner) => {
                        self.sinks(inner, vars, next, behind_mut, enclosing, out);
                    }
                });
            }
        }
    }
}
