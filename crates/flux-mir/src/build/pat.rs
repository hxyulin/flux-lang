//! Pattern testing, binding, `let`, `if let`, and `match` lowering.

use super::*;

impl Builder<'_> {
    pub(super) fn annotate_pat_source(&mut self, pat: PatId, source: &PatPlace) {
        if self.types.let_regions.get(pat).is_none() {
            return;
        }
        match source {
            PatPlace::Place(place) => self.annotate_let_source(pat, place.clone()),
            PatPlace::Upvar(..) => self.errors.push(flux_hir::Diagnostic::new(
                self.pat_range(pat),
                "lifetime annotations on uncaptured places in closures are not supported yet",
            )),
        }
    }

    pub(super) fn annotate_let_source(&mut self, pat: PatId, source: Place) {
        if self.types.let_regions.get(pat).is_some() {
            let range = self.pat_range(pat);
            let local = self.annotation_locals[pat];
            self.region_relations.push((
                source,
                local.into(),
                flux_ty::regions::Variance::Covariant,
                range,
            ));
        }
    }

    pub(super) fn annotate_let_bindings(&mut self, pat: PatId) {
        let Some((ty, regions)) = self.types.let_regions.get(pat) else {
            return;
        };
        let local = self.locals.alloc(LocalDecl {
            ty: *ty,
            kind: LocalKind::Temp,
        });
        self.annotation_locals.insert(pat, local);
        self.region_annotations
            .push((local, regions.clone(), self.pat_range(pat)));
        self.annotated_pattern(pat, local.into());
    }

    /// Project the annotation through the pattern without generating reads or
    /// tests: an uninitialized destructuring declaration has no value yet.
    pub(super) fn annotated_pattern(&mut self, pat: PatId, mut place: Place) {
        for _ in 0..self.types.pat_derefs.get(pat).copied().unwrap_or(0) {
            place = place.deref();
        }
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Bind { binding, sub } => {
                let mut dest = Place::from(self.binding_locals[*binding]);
                if self.types.pat_refs.get(pat).is_some() {
                    dest = dest.deref();
                }
                self.region_relations.push((
                    place.clone(),
                    dest,
                    flux_ty::regions::Variance::Invariant,
                    self.pat_range(pat),
                ));
                if let Some(sub) = sub {
                    self.annotated_pattern(*sub, place);
                }
            }
            Pat::Tuple { pats, rest } => {
                let count = flux_solve::fields(&self.typed.sigs, self.place_ty(&place))
                    .map_or(0, |f| f.len());
                for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                    self.annotated_pattern(p, place.field(i));
                }
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let count = self.items.structs[*strukt].variant(*variant).fields.len();
                let place = self.variant_place(place, *strukt, *variant);
                for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                    self.annotated_pattern(p, place.field(i));
                }
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                let place = self.variant_place(place, *strukt, *variant);
                for &(name, p) in self.body.lists[*fields].iter() {
                    self.annotated_pattern(
                        p,
                        place.field(self.struct_field(*strukt, *variant, name)),
                    );
                }
            }
            Pat::Ref { pat, .. } => self.annotated_pattern(*pat, place.deref()),
            Pat::Or(pats) => {
                for &p in self.body.lists[*pats].iter() {
                    self.annotated_pattern(p, place.clone());
                }
            }
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                // All elements and subslices share the sequence's region slots.
                for &p in self.body.lists[*prefix]
                    .iter()
                    .chain(self.body.lists[*suffix].iter())
                {
                    self.annotated_pattern(
                        p,
                        place.project(ProjectionElem::ConstantIndex {
                            offset: 0,
                            min_length: 1,
                            from_end: false,
                        }),
                    );
                }
                if let Some(p) = slice {
                    self.annotated_pattern(*p, place);
                }
            }
            Pat::Missing | Pat::Wild | Pat::Unit(..) | Pat::Expr(_) | Pat::Range { .. } => {}
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before MIR lowering"),
        }
    }

    /// `place` as variant `variant` of `strukt`, or itself for a struct.
    pub(super) fn variant_place(&self, place: Place, strukt: StructId, variant: u32) -> Place {
        if self.items.structs[strukt].variants.is_some() {
            place.project(ProjectionElem::Downcast(variant))
        } else {
            place
        }
    }

    /// The borrows in `expr` whose temporaries live as long as a `let`'s
    /// bindings when `expr` is its initializer: those it evaluates to, or
    /// to a tuple, struct or borrow of, as rustc extends them.
    pub(super) fn extending_refs(&self, expr: ExprId, out: &mut Vec<ExprId>) {
        match &self.body.exprs[expr] {
            Expr::Pin(inner) | Expr::Ref { expr: inner, .. } => {
                out.push(expr);
                self.extended_operand(*inner, out);
            }
            Expr::Tuple(fields) | Expr::Array(fields) => {
                for &field in self.body.lists[*fields].iter() {
                    self.extending_refs(field, out);
                }
            }
            Expr::Record { fields, .. } => {
                for &(_, field) in self.body.lists[*fields].iter() {
                    self.extending_refs(field, out);
                }
            }
            Expr::Block {
                tail: Some(tail), ..
            } => self.extending_refs(*tail, out),
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.extending_refs(*then_branch, out);
                if let Some(else_branch) = else_branch {
                    self.extending_refs(*else_branch, out);
                }
            }
            Expr::Match { arms, .. } => {
                for arm in self.body.lists[*arms].iter() {
                    self.extending_refs(arm.body, out);
                }
            }
            Expr::Cast { expr: inner, .. } => self.extending_refs(*inner, out),
            // Only a constructor named directly extends: not `Self(..)`, nor a
            // variant of an alias or of `<E<u8>>`.
            Expr::Call { callee, args }
                if matches!(
                    self.body.exprs[*callee],
                    Expr::Path(Res::Struct(_) | Res::Variant(..))
                ) && self.body.generic_args.get(*callee).is_none_or(|written| {
                    !written.self_type
                        && written.alias.is_none()
                        && written.qualified_constructor.is_none()
                }) =>
            {
                for &arg in self.body.lists[*args].iter() {
                    self.extending_refs(arg, out);
                }
            }
            _ => {}
        }
    }

    /// The borrows in the operand of an extended borrow, which are
    /// extended too: those the operand evaluates to, and what it reaches
    /// through dereferences, fields and elements: `&*&make()` and
    /// `&(&make()).0`, but not `&(&make(),).0`.
    pub(super) fn extended_operand(&self, expr: ExprId, out: &mut Vec<ExprId>) {
        let mut place = expr;
        while let Expr::Unary {
            op: UnaryOp::Deref,
            operand: inner,
        }
        | Expr::Field { expr: inner, .. }
        | Expr::Index { base: inner, .. } = self.body.exprs[place]
        {
            place = inner;
        }
        if let Expr::Ref { expr: inner, .. } = self.body.exprs[place] {
            out.push(place);
            self.extended_operand(inner, out);
        } else if place == expr {
            self.extending_refs(expr, out);
        }
    }

    pub(super) fn extending_pattern(&self, pat: PatId) -> bool {
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Bind { binding, .. } => self.body.bindings[*binding].by_ref.is_some(),
            Pat::Tuple { .. }
            | Pat::TupleStruct { .. }
            | Pat::Record { .. }
            | Pat::Slice { .. } => pattern
                .children(&self.body.lists)
                .any(|child| self.extending_pattern(child)),
            _ => false,
        }
    }

    /// `let pat = init;`.
    pub(super) fn lower_let(&mut self, pat: PatId, init: ExprId) {
        match self.body.pats[pat] {
            Pat::Bind { binding, sub: None } if self.types.pat_refs.get(pat).is_none() => {
                let local = self.binding_locals[binding];
                self.lower_into(init, &local.into());
                self.annotate_let_source(pat, local.into());
            }
            // A wildcard still checks a pointer's binder coercion. Merely
            // mentioning the source place would discard that static proof.
            Pat::Wild if self.types.reified.get(init).is_some() => {
                self.lower_operand(init);
            }
            // A coerced place transfers ownership even when its result is
            // discarded. Retain the written annotation's region requirements.
            Pat::Wild
                if self.types.unsizes.get(init).is_some()
                    && is_place(self.body, self.types, init) =>
            {
                let value = self.temp_for(init);
                self.annotate_let_source(pat, value.into());
            }
            // `let _ = place;` does not read the place, nor does a
            // closure capture it for that.
            Pat::Wild if is_place(self.body, self.types, init) => {
                let PatPlace::Place(place) = self.pat_place(init) else {
                    if self.types.let_regions.get(pat).is_some() {
                        self.errors.push(flux_hir::Diagnostic::new(self.pat_range(pat),
                            "lifetime annotations on uncaptured places in closures are not supported yet"));
                    }
                    return;
                };
                self.annotate_let_source(pat, place.clone());
                let range = self.range(init);
                let block = self.block();
                self.blocks[block.index()].0.push(Statement {
                    kind: StatementKind::PlaceMention(place),
                    range,
                });
            }
            _ => {
                let place = self.let_pattern_place(pat, init);

                self.match_irrefutable(pat, place, self.range(init));
            }
        }
    }

    pub(super) fn let_pattern_place(&mut self, pat: PatId, init: ExprId) -> PatPlace {
        // A written ref binding extends the initializer's place just like an
        // explicit borrow in the initializer extends its operand.
        let extend = self.extending_pattern(pat);
        let saved = std::mem::replace(&mut self.extending, extend);
        let place = self.pat_place(init);
        self.extending = saved;
        self.annotate_pat_source(pat, &place);
        place
    }

    /// `let pat = init else { .. };`: the bindings if `init` matches,
    /// else the block, which diverges.
    pub(super) fn lower_let_else(
        &mut self,
        pat: PatId,
        init: ExprId,
        else_branch: ExprId,
        scope: usize,
        at: usize,
    ) {
        let range = self.range(init);
        let place = self.let_pattern_place(pat, init);
        let (_, after) = self
            .extend_at
            .expect("let initializer has an extension scope");
        let otherwise = self.new_block();
        let matched = self.new_block();
        for exit in self.test(pat, place, otherwise, range) {
            self.current = Some(exit.block);
            self.bind_all(&exit.binds, range);
            self.goto(matched, range);
        }
        // On failure, the short-lived initializer temporaries drop first,
        // then those whose lifetime would have been extended on success.
        self.current = Some(otherwise);
        let temps = self.scopes.len() - 1;
        self.leave_scopes(temps, false, range);
        let extended: Vec<_> = self.scopes[scope].locals[at..after].to_vec();
        for (local, origin) in extended.into_iter().rev() {
            self.end_local(local, origin, true, false, range);
        }
        self.lower_operand(else_branch);
        if self.current.is_some() {
            self.terminate(TerminatorKind::Unreachable, range);
        }
        self.current = Some(matched);
    }

    /// Binds the bindings of `pat`, which matches the value in `place`
    /// whatever it is.
    pub(super) fn match_irrefutable(&mut self, pat: PatId, place: PatPlace, range: TextRange) {
        if !self.tests(pat) {
            // Nothing to test, so nowhere to fail to.
            let here = self.block();
            for exit in self.test(pat, place, here, range) {
                self.bind_all(&exit.binds, range);
            }
            return;
        }
        let never = self.new_block();
        let matched = self.new_block();
        for exit in self.test(pat, place, never, range) {
            self.current = Some(exit.block);
            self.bind_all(&exit.binds, range);
            self.goto(matched, range);
        }
        self.current = Some(never);
        self.terminate(TerminatorKind::Unreachable, range);
        self.current = Some(matched);
    }

    /// Whether matching `pat` tests anything: which variant an enum
    /// holds, or what a value is.
    pub(super) fn tests(&self, pat: PatId) -> bool {
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&self.body.pats[pat]);
        match pattern {
            Pat::Expr(_) | Pat::Range { .. } | Pat::Or(_) => true,
            Pat::TupleStruct { strukt, .. } | Pat::Record { strukt, .. } | Pat::Unit(strukt, _)
                if self.items.structs[*strukt].variant_count() > 1 =>
            {
                true
            }
            data => data
                .children(&self.body.lists)
                .any(|child| self.tests(child)),
        }
    }

    /// A local for each binding in `pat`, in the innermost block's scope.
    pub(super) fn declare_bindings(&mut self, pat: PatId) {
        let mut bindings = Vec::new();
        self.binding_pats(pat, &mut bindings);
        for (binding, range) in bindings {
            let scope = self
                .scopes
                .iter_mut()
                .rev()
                .find(|s| s.kind != ScopeKind::Temps)
                .expect("bodies have a scope");
            // Alternatives share the guard's let-chain bindings with the
            // arm body, but each evaluates and cleans up its own guard.
            let local = if let Some(&local) = self.binding_locals.get(binding) {
                local
            } else {
                let data = &self.body.bindings[binding];
                let ty = self
                    .types
                    .binding_types
                    .get(binding)
                    .copied()
                    .unwrap_or(Ty::ERROR);
                let local = self.locals.alloc(LocalDecl {
                    ty,
                    kind: LocalKind::User {
                        name: data.name,
                        mutable: data.mutable,
                    },
                });
                self.binding_locals.insert(binding, local);
                self.binding_ranges.insert(binding, range);
                scope.bindings.push(binding);
                local
            };
            scope.locals.push((local, range));
        }
    }

    /// Preserve the relative order of guard temporaries and shared bindings
    /// when scheduling the arm's cleanup.
    pub(super) fn merge_guard_scopes(
        &mut self,
        first_binding: usize,
        alternatives: Vec<Vec<(Local, TextRange)>>,
    ) {
        let scope = self.scopes.last_mut().expect("arm scope");
        let bindings: Vec<_> = scope.bindings[first_binding..]
            .iter()
            .map(|&binding| (self.binding_locals[binding], self.binding_ranges[binding]))
            .collect();
        let mut between = vec![Vec::new(); bindings.len() + 1];
        for locals in alternatives {
            let mut next = 0;
            for (local, range) in locals {
                if bindings
                    .get(next)
                    .is_some_and(|&(binding, _)| binding == local)
                {
                    next += 1;
                } else {
                    between[next].push((local, range));
                }
            }
            debug_assert_eq!(next, bindings.len());
        }
        for (mut temps, binding) in between
            .into_iter()
            .zip(bindings.into_iter().map(Some).chain([None]))
        {
            scope.locals.append(&mut temps);
            scope.locals.extend(binding);
        }
    }

    /// The bindings in `pat`, each once with its first pattern's range.
    pub(super) fn binding_pats(&self, pat: PatId, out: &mut Vec<(BindingId, TextRange)>) {
        if let Pat::Bind { binding, .. } = self.body.pats[pat]
            && !out.iter().any(|&(b, _)| b == binding)
        {
            out.push((binding, self.pat_range(pat)));
        }
        for child in self.body.pats[pat].children(&self.body.lists) {
            self.binding_pats(child, out);
        }
    }

    /// Tests whether the value in `place` matches `pat`, going to `fail`
    /// if it does not, and gives where control goes if it does: one exit
    /// per way of matching, more than one for an or-pattern, each with
    /// the places its bindings bind. Tests read only the parts of the
    /// place they look at, at `range`, the scrutinee.
    pub(super) fn test(
        &mut self,
        pat: PatId,
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let mut place = place;
        for _ in 0..self.types.pat_derefs.get(pat).copied().unwrap_or(0) {
            place = place.deref();
        }
        let here = |b: &mut Self| {
            vec![Exit {
                block: b.block(),
                binds: Vec::new(),
                resume: fail,
            }]
        };
        let body = self.body;
        let pattern = self
            .types
            .resolved_patterns
            .get(pat)
            .unwrap_or(&body.pats[pat]);
        match pattern {
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before MIR lowering"),
            Pat::Missing | Pat::Wild => here(self),
            Pat::Bind { binding, sub } => {
                let mut exits = match sub {
                    Some(sub) => self.test(*sub, place.clone(), fail, range),
                    None => here(self),
                };
                // As rustc, after the subpattern's: `x @ Some(y)` moves
                // `y` out before `x` would take the whole.
                let place = self.resolve(place, range);
                for exit in &mut exits {
                    exit.binds.push((
                        *binding,
                        place.clone(),
                        self.types.pat_refs.get(pat).copied(),
                    ));
                }
                exits
            }
            Pat::Tuple { pats, rest } => {
                let count = flux_solve::fields(&self.typed.sigs, self.pat_place_ty(&place))
                    .map_or(0, |f| f.len());
                let parts = positions(&self.body.lists[*pats], *rest, count)
                    .map(|(i, p)| (p, place.field(i)))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                let place = self.test_variant(*strukt, *variant, place, fail, range);
                let count = self.items.structs[*strukt].variant(*variant).fields.len();
                let parts = positions(&self.body.lists[*pats], *rest, count)
                    .map(|(i, p)| (p, place.field(i)))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                let place = self.test_variant(*strukt, *variant, place, fail, range);
                let parts = self.body.lists[*fields]
                    .iter()
                    .map(|&(name, p)| (p, place.field(self.struct_field(*strukt, *variant, name))))
                    .collect();
                self.test_all(parts, fail, range)
            }
            Pat::Unit(strukt, variant) => {
                self.test_variant(*strukt, *variant, place, fail, range);
                here(self)
            }
            Pat::Expr(expr) => {
                let place = self.resolve(place, range);
                self.note_test(&place);
                if let Expr::Literal(Literal::ByteStr(bytes)) = &body.exprs[*expr] {
                    self.byte_string_test(place, bytes, fail, range);
                } else if let Expr::Literal(Literal::Bool(value)) = body.exprs[*expr] {
                    let ok = self.new_block();
                    let (on_false, otherwise) = if value { (fail, ok) } else { (ok, fail) };
                    self.terminate(
                        TerminatorKind::SwitchInt {
                            discr: Operand::Copy(place),
                            targets: vec![(0, on_false)],
                            otherwise,
                            variants: None,
                        },
                        range,
                    );
                    self.current = Some(ok);
                } else if let Some(&eq) = self.types.overloads.get(*expr) {
                    // A string is compared by `<str as PartialEq>::eq`, as
                    // rustc's MIR does.
                    let value = self.lower_operand(*expr);
                    self.str_eq_test(eq, place, value, fail, range);
                } else {
                    let value = self.lower_operand(*expr);
                    let ty = self.expr_ty(*expr);
                    if matches!(
                        ty.kind(),
                        TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Array(..)
                    ) || flux_ty::slice_pattern_element(ty).is_some()
                    {
                        let constant = self.temp(ty);
                        self.assign(&constant.into(), Rvalue::Use(value), range);
                        self.structural_constant_test(place, constant.into(), ty, fail, range);
                    } else {
                        self.compare(BinOp::Eq, place, value, fail, range);
                    }
                }
                here(self)
            }
            Pat::Range {
                start,
                end,
                inclusive,
            } => {
                let place = self.resolve(place, range);
                self.note_test(&place);
                if let Some(start) = start {
                    let value = self.lower_operand(*start);
                    self.compare(BinOp::Ge, place.clone(), value, fail, range);
                }
                if let Some(end) = end {
                    let value = self.lower_operand(*end);
                    let op = if *inclusive { BinOp::Le } else { BinOp::Lt };
                    self.compare(op, place, value, fail, range);
                }
                here(self)
            }
            Pat::Or(alternatives) => {
                // Disjoint, exhaustive boolean literals have one way of
                // matching any particular value, with no bindings. Share
                // their continuation instead of multiplying the exits of
                // every subsequent field (2^n for n boolean columns).
                // A failed guard can skip both alternatives: the other
                // literal cannot match. Keep the read, including captures
                // and initialization/borrow checks, even though both switch
                // targets are the same. Overlapping alternatives must retain
                // separate exits, since a guard can run again for each.
                let boolean = |pat| match body.pats[pat] {
                    Pat::Expr(expr) => match body.exprs[expr] {
                        Expr::Literal(Literal::Bool(value)) => Some(value),
                        _ => None,
                    },
                    _ => None,
                };
                if let [a, b] = &self.body.lists[*alternatives][..]
                    && let (Some(av), Some(bv)) = (boolean(*a), boolean(*b))
                    && av != bv
                    && self.types.pat_derefs.get(*a) == self.types.pat_derefs.get(*b)
                {
                    // Match ergonomics records implicit dereferences on the
                    // literal children, not on the or-pattern itself.
                    for _ in 0..self.types.pat_derefs.get(*a).copied().unwrap_or(0) {
                        place = place.deref();
                    }
                    let place = self.resolve(place, range);
                    self.note_test(&place);
                    let ok = self.new_block();
                    self.terminate(
                        TerminatorKind::SwitchInt {
                            discr: Operand::Copy(place),
                            targets: vec![(0, ok)],
                            otherwise: ok,
                            variants: None,
                        },
                        range,
                    );
                    self.current = Some(ok);
                    return here(self);
                }
                let mut exits = Vec::new();
                for (i, &alt) in self.body.lists[*alternatives].iter().enumerate() {
                    let last = i + 1 == alternatives.len();
                    let next = if last { fail } else { self.new_block() };
                    exits.extend(self.test(alt, place.clone(), next, range));
                    self.current = (!last).then_some(next);
                }
                exits
            }
            Pat::Ref { pat: inner, .. } => self.test(*inner, place.deref(), fail, range),
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => self.test_slice(
                &self.body.lists[*prefix],
                *slice,
                &self.body.lists[*suffix],
                place,
                fail,
                range,
            ),
        }
    }

    /// A byte literal tests slice length before reading its bytes. Arrays
    /// already have the checked literal length, so need only element tests.
    pub(super) fn byte_string_test(
        &mut self,
        place: Place,
        bytes: &[u8],
        fail: BasicBlock,
        range: TextRange,
    ) {
        let slice = matches!(self.place_ty(&place).kind(), TyKind::Ref(_, pointee) if matches!(pointee.kind(), TyKind::Slice(_)));
        let place = place.deref();
        if slice {
            let len = self.temp(Ty::int(IntTy::Usize));
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                },
                range,
            );
            self.compare(
                BinOp::Eq,
                len.into(),
                Operand::Const(Constant::int(bytes.len() as i128, IntTy::Usize)),
                fail,
                range,
            );
        }
        for (offset, &byte) in bytes.iter().enumerate() {
            let element = place.project(ProjectionElem::ConstantIndex {
                offset: offset as u32,
                min_length: bytes.len() as u32,
                from_end: false,
            });
            self.compare(
                BinOp::Eq,
                element,
                Operand::Const(Constant::int(i128::from(byte), IntTy::U8)),
                fail,
                range,
            );
        }
    }

    /// `[a, b, .., z]` on an array or slice in `place`: a slice's length
    /// is tested first (`== 3`, or `>= 3` with `..`), then the elements,
    /// each a place of its own at a constant index from the start or,
    /// after `..`, from the end, as rustc's. `rest @ ..` binds the part
    /// between them.
    pub(super) fn test_slice(
        &mut self,
        prefix: &[PatId],
        slice: Option<PatId>,
        suffix: &[PatId],
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let usize = IntTy::Usize;
        let (p, s) = (prefix.len() as u32, suffix.len() as u32);
        // An array's length is known: its elements are counted from the
        // start.
        let array_len = match self.pat_place_ty(&place).kind() {
            TyKind::Array(_, n) => Some(n.as_usize().unwrap_or(0) as u32),
            _ => None,
        };
        // Neither the length (`[..]` matches any) nor wildcards read the
        // place, which a closure need not capture then.
        let wild = |pat: &PatId| matches!(self.body.pats[*pat], Pat::Wild | Pat::Missing);
        let any_len = prefix.is_empty() && suffix.is_empty() && slice.is_some();
        if (array_len.is_some() || any_len) && prefix.iter().chain(&slice).chain(suffix).all(wild) {
            return vec![Exit {
                block: self.block(),
                binds: Vec::new(),
                resume: fail,
            }];
        }
        let place = self.resolve(place, range);
        if array_len.is_none() && !any_len {
            self.note_test(&place);
            let len = self.temp(Ty::int(usize));
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                },
                range,
            );
            let op = if slice.is_some() {
                BinOp::Ge
            } else {
                BinOp::Eq
            };
            let count = Operand::Const(Constant::int(i128::from(p + s), usize));
            self.compare(op, len.into(), count, fail, range);
        }
        let min_length = array_len.unwrap_or(p + s);
        let at = |offset: u32, from_end: bool| {
            let (offset, from_end) = match array_len {
                Some(n) if from_end => (n - offset, false),
                _ => (offset, from_end),
            };
            PatPlace::Place(place.project(ProjectionElem::ConstantIndex {
                offset,
                min_length,
                from_end,
            }))
        };
        let mut parts = Vec::new();
        for (i, &pat) in prefix.iter().enumerate() {
            parts.push((pat, at(i as u32, false)));
        }
        for (j, &pat) in suffix.iter().enumerate() {
            parts.push((pat, at(s - j as u32, true)));
        }
        if let Some(rest) = slice {
            let part = match array_len {
                Some(n) => ProjectionElem::Subslice {
                    from: p,
                    to: n.saturating_sub(s),
                    from_end: false,
                },
                None => ProjectionElem::Subslice {
                    from: p,
                    to: s,
                    from_end: true,
                },
            };
            parts.push((rest, PatPlace::Place(place.project(part))));
        }
        self.test_all(parts, fail, range)
    }

    /// Tests the patterns of the parts of a value in turn. A part that
    /// fails resumes the alternatives of an or-pattern before it, so
    /// every way of matching is tried, in order.
    pub(super) fn test_all(
        &mut self,
        parts: Vec<(PatId, PatPlace)>,
        fail: BasicBlock,
        range: TextRange,
    ) -> Vec<Exit> {
        let mut exits = vec![Exit {
            block: self.block(),
            binds: Vec::new(),
            resume: fail,
        }];
        for (pat, place) in parts {
            let mut next = Vec::new();
            for exit in exits {
                self.current = Some(exit.block);
                for sub in self.test(pat, place.clone(), exit.resume, range) {
                    let mut binds = exit.binds.clone();
                    binds.extend(sub.binds);
                    next.push(Exit {
                        block: sub.block,
                        binds,
                        resume: sub.resume,
                    });
                }
            }
            exits = next;
        }
        exits
    }

    /// Notes that a pattern of a `match` with guards tests `place`.
    pub(super) fn note_test(&mut self, place: &Place) {
        if let Some(tested) = &mut self.tested {
            tested.push(place.clone());
        }
    }

    /// Tests that the enum in `place` holds variant `variant`; gives the
    /// place of that variant, or `place` itself for a struct.
    pub(super) fn test_variant(
        &mut self,
        strukt: StructId,
        variant: u32,
        place: PatPlace,
        fail: BasicBlock,
        range: TextRange,
    ) -> PatPlace {
        let data = &self.items.structs[strukt];
        if !data.is_enum() {
            return place;
        }
        // A single-variant enum needs no discriminant read. If none of
        // its fields are read either, a closure need not capture it.
        let place = if data.variant_count() > 1 {
            let place = self.resolve(place, range);
            self.note_test(&place);
            let int = flux_ty::discriminant_ty(self.items, strukt);
            let discriminant = self.temp(Ty::int(int));
            self.assign(
                &discriminant.into(),
                Rvalue::Discriminant(place.clone()),
                range,
            );
            let ok = self.new_block();
            self.terminate(
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(discriminant.into()),
                    targets: vec![(u128::from(variant), ok)],
                    otherwise: fail,
                    variants: Some(strukt),
                },
                range,
            );
            self.current = Some(ok);
            PatPlace::Place(place)
        } else {
            place
        };
        // The fields of an only variant are captured without naming it.
        match place {
            PatPlace::Place(place) => PatPlace::Place(place.downcast(variant)),
            place @ PatPlace::Upvar(..) => place,
        }
    }

    /// The discriminant of variant `variant` of enum `strukt`: a literal's
    /// value, or the constant of an expression plus the variants since.
    pub(super) fn variant_discriminant(
        &mut self,
        strukt: StructId,
        variant: u32,
        range: TextRange,
    ) -> Operand {
        let int = flux_ty::discriminant_ty(self.items, strukt);
        let variants = self.items.structs[strukt]
            .variants
            .as_ref()
            .expect("an enum");
        match variants[variant as usize].discriminant {
            flux_hir::Discriminant::Value(value) => Operand::Const(Constant::int(value, int)),
            flux_hir::Discriminant::Const { konst, offset } => {
                let value = Operand::Const(Constant::Item {
                    id: konst,
                    args: Ty::list(&[]),
                    ty: Ty::int(int),
                });
                if offset == 0 {
                    return value;
                }
                let sum = self.temp(Ty::int(int));
                let offset = Operand::Const(Constant::int(i128::from(offset), int));
                self.assign(
                    &sum.into(),
                    Rvalue::BinaryOp(BinOp::Add, value, offset),
                    range,
                );
                Operand::Copy(sum.into())
            }
        }
    }

    /// Goes on if `place op value`, else to `fail`.
    /// Compare constant patterns field by field. Aggregate equality is not a
    /// scalar MIR operation, and user PartialEq code must never define a test.
    pub(super) fn structural_constant_test(
        &mut self,
        place: Place,
        constant: Place,
        ty: Ty,
        fail: BasicBlock,
        range: TextRange,
    ) {
        if let Some(element) = flux_ty::slice_pattern_element(ty) {
            self.slice_constant_test(place, constant, element, fail, range);
        } else if let TyKind::Adt(adt, _) = ty.kind()
            && self.items.structs[adt.strukt].is_enum()
        {
            let int = Ty::int(flux_ty::discriminant_ty(self.items, adt.strukt));
            let actual = self.temp(int);
            let expected = self.temp(int);
            self.assign(&actual.into(), Rvalue::Discriminant(place.clone()), range);
            self.assign(
                &expected.into(),
                Rvalue::Discriminant(constant.clone()),
                range,
            );
            self.compare(
                BinOp::Eq,
                actual.into(),
                Operand::Copy(expected.into()),
                fail,
                range,
            );
            let variants = flux_solve::variants(&self.typed.sigs, ty).expect("an enum");
            let join = self.new_block();
            let mut targets = Vec::new();
            for _ in &variants {
                targets.push(self.new_block());
            }
            self.terminate(
                TerminatorKind::SwitchInt {
                    discr: Operand::Copy(actual.into()),
                    targets: targets
                        .iter()
                        .enumerate()
                        .map(|(i, &block)| (i as u128, block))
                        .collect(),
                    otherwise: fail,
                    variants: Some(adt.strukt),
                },
                range,
            );
            for (index, (fields, block)) in variants.into_iter().zip(targets).enumerate() {
                self.current = Some(block);
                for (field, &field_ty) in fields.iter().enumerate() {
                    self.structural_constant_test(
                        place.clone().downcast(index as u32).field(field as u32),
                        constant.clone().downcast(index as u32).field(field as u32),
                        field_ty,
                        fail,
                        range,
                    );
                }
                self.goto(join, range);
            }
            self.current = Some(join);
        } else if let TyKind::Array(elem, len) = ty.kind() {
            let len = len.as_usize().expect("checked structural array") as u32;
            for offset in 0..len {
                let index = ProjectionElem::ConstantIndex {
                    offset,
                    min_length: len,
                    from_end: false,
                };
                self.structural_constant_test(
                    place.project(index),
                    constant.project(index),
                    elem,
                    fail,
                    range,
                );
            }
        } else if let Some(fields) = flux_solve::fields(&self.typed.sigs, ty) {
            for (index, &field) in fields.iter().enumerate() {
                self.structural_constant_test(
                    place.field(index as u32),
                    constant.field(index as u32),
                    field,
                    fail,
                    range,
                );
            }
        } else {
            self.compare(BinOp::Eq, place, Operand::Copy(constant), fail, range);
        }
    }

    /// Tests equal-length slices element by element, including at compile time.
    pub(super) fn slice_constant_test(
        &mut self,
        place: Place,
        constant: Place,
        element: Ty,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let place = place.deref();
        let constant = constant.deref();
        let usize = Ty::int(IntTy::Usize);
        let length = self.temp(usize);
        let expected_length = self.temp(usize);
        for (slice, len) in [(place.clone(), length), (constant.clone(), expected_length)] {
            self.assign(
                &len.into(),
                Rvalue::Len {
                    place: slice,
                    borrows: false,
                },
                range,
            );
        }
        self.compare(
            BinOp::Eq,
            length.into(),
            Operand::Copy(expected_length.into()),
            fail,
            range,
        );
        let index = self.temp(usize);
        self.assign(
            &index.into(),
            Rvalue::Use(Operand::Const(Constant::int(0, IntTy::Usize))),
            range,
        );
        let next = self.new_block();
        let done = self.new_block();
        self.goto(next, range);
        self.current = Some(next);
        self.compare(
            BinOp::Lt,
            index.into(),
            Operand::Copy(length.into()),
            done,
            range,
        );
        let elem = ProjectionElem::Index(index);
        self.structural_constant_test(
            place.project(elem),
            constant.project(elem),
            element,
            fail,
            range,
        );
        self.assign(
            &index.into(),
            Rvalue::BinaryOp(
                BinOp::Add,
                Operand::Copy(index.into()),
                Operand::Const(Constant::int(1, IntTy::Usize)),
            ),
            range,
        );
        self.goto(next, range);
        self.current = Some(done);
    }

    pub(super) fn compare(
        &mut self,
        op: BinOp,
        place: Place,
        value: Operand,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let holds = self.temp(Ty::BOOL);
        self.assign(
            &holds.into(),
            Rvalue::BinaryOp(op, Operand::Copy(place), value),
            range,
        );
        let ok = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(holds.into()),
                targets: vec![(0, fail)],
                otherwise: ok,
                variants: None,
            },
            range,
        );
        self.current = Some(ok);
    }

    /// Goes on if the `&str` in `place` equals `value`, to `fail` if not.
    pub(super) fn str_eq_test(
        &mut self,
        eq: flux_ty::Instance,
        place: Place,
        value: Operand,
        fail: BasicBlock,
        range: TextRange,
    ) {
        let holds = self.temp(Ty::BOOL);
        let args = vec![Operand::Copy(place), value];
        self.call(eq.function, eq.args, args, &holds.into(), range);
        let ok = self.new_block();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(holds.into()),
                targets: vec![(0, fail)],
                otherwise: ok,
                variants: None,
            },
            range,
        );
        self.current = Some(ok);
    }

    /// Binds `binding` to the value in `place`, or a reference to it, at
    /// the binding. A move out of what may not be moved out of is at
    /// `scrutinee`, where rustc reports it.
    pub(super) fn bind(
        &mut self,
        binding: BindingId,
        place: Place,
        by_ref: Option<Mutability>,
        scrutinee: TextRange,
    ) {
        let local = self.binding_locals[binding];
        let mut range = self
            .binding_ranges
            .get(binding)
            .copied()
            .unwrap_or_default();
        let rvalue = match by_ref {
            Some(mutability) => Rvalue::Ref {
                raw: false,
                mutability,
                place,
                two_phase: false,
            },
            None => {
                let operand = self.read(place.clone());
                if let Operand::Move(_) = operand
                    && (place.has_deref() || self.in_drop_owner(&place))
                {
                    range = scrutinee;
                }
                Rvalue::Use(operand)
            }
        };
        self.assign(&local.into(), rvalue, range);
    }

    pub(super) fn bind_all(
        &mut self,
        binds: &[(BindingId, Place, Option<Mutability>)],
        scrutinee: TextRange,
    ) {
        for (binding, place, by_ref) in binds {
            self.bind(*binding, place.clone(), *by_ref, scrutinee);
        }
    }

    /// Whether `place` is inside a value whose type has a `Drop` impl.
    pub(super) fn in_drop_owner(&self, place: &Place) -> bool {
        (0..place.projection.len()).any(|len| {
            let base = Place {
                local: place.local,
                projection: place.projection.prefix(len),
            };
            matches!(
                self.place_ty(&base).kind(),
                TyKind::Adt(adt, _)
                    if flux_solve::traits::drop_impl(self.items, &self.typed.sigs, adt.strukt).is_some()
            )
        })
    }

    /// Whether binding `binding` takes a value that is not `Copy`, which
    /// a guard must not move: it reads the place instead.
    pub(super) fn binds_value(&self, binding: BindingId) -> bool {
        let ty = self.locals[self.binding_locals[binding]].ty;
        !self.is_copy(ty)
    }

    /// `match scrutinee { arms }`: each arm's pattern is tested in turn,
    /// then its guard; the first that matches binds and runs its body.
    pub(super) fn lower_match(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        dest: &Place,
        range: TextRange,
    ) {
        let at = self.range(scrutinee);
        let place = self.pat_place(scrutinee);
        let join = self.new_block();
        let guarded = arms.iter().any(|arm| arm.guard.is_some());
        let mut tested = Vec::new();
        let mut guards = Vec::new();
        let left = self.lower_switch_match_prefix(arms, &place, dest, join, at, range);
        if left.len() < arms.len()
            && let PatPlace::Place(place) = &place
        {
            let derefs = self.types.pat_derefs.get(arms[0].pat).copied();
            tested.push((0..derefs.unwrap_or(0)).fold(place.clone(), |place, _| place.deref()));
        }
        let arms = left;
        for arm in arms {
            let next = self.new_block();
            self.scoped(ScopeKind::Block, range, |b| {
                b.declare_bindings(arm.pat);
                let first_guard_binding = b.scopes.last().expect("arm scope").bindings.len();
                let mut guard_scopes = Vec::new();
                b.tested = guarded.then(Vec::new);
                let exits = b.test(arm.pat, place.clone(), next, at);
                tested.extend(b.tested.take().unwrap_or_default());
                let body = b.new_block();
                for exit in exits {
                    b.current = Some(exit.block);
                    if let Some(guard) = arm.guard {
                        let (later, now): (Vec<_>, Vec<_>) =
                            exit.binds
                                .iter()
                                .cloned()
                                .partition(|(binding, _, by_ref)| {
                                    by_ref.is_none() && b.binds_value(*binding)
                                });
                        // The guard can read mutable pattern bindings but
                        // cannot move or mutate through them. Keep those
                        // temporary loans separate from the arm's bindings:
                        // a loan returned by the arm starts only after the
                        // guard succeeds.
                        let mut guard_locals = Vec::new();
                        for &(binding, _, by_ref) in &now {
                            if by_ref == Some(Mutability::Mut) {
                                let arm_local = b.binding_locals[binding];
                                let guard_local = b.locals.alloc(b.locals[arm_local].clone());
                                b.binding_locals.insert(binding, guard_local);
                                guard_locals.push((binding, arm_local, guard_local));
                            }
                        }
                        b.bind_all(&now, at);
                        for (binding, place, _) in &later {
                            b.guard_places.insert(*binding, place.clone());
                        }
                        let guard_range = b.range(guard);
                        let pass = b.new_block();
                        let failed = b.new_block();
                        let outer = b.guard_bindings.len();
                        b.guard_bindings
                            .extend(exit.binds.iter().map(|&(binding, _, _)| binding));
                        let entry = b.block();
                        let from = b.blocks[entry.index()].0.len();
                        let first = b.blocks.len();
                        let guard_start = b.scopes.last().expect("arm scope").locals.len();
                        if b.has_let(guard) {
                            b.lower_condition(guard, pass, failed);
                        } else {
                            let cond =
                                b.scoped(ScopeKind::Temps, guard_range, |b| b.lower_operand(guard));
                            b.terminate(
                                TerminatorKind::SwitchInt {
                                    discr: cond,
                                    targets: vec![(0, failed)],
                                    otherwise: pass,
                                    variants: None,
                                },
                                guard_range,
                            );
                        }
                        guards.push(GuardCode {
                            entry,
                            from,
                            blocks: first..b.blocks.len(),
                            pass,
                            values: exit
                                .binds
                                .iter()
                                .filter(|(_, _, by_ref)| by_ref.is_none())
                                .map(|(binding, place, _)| {
                                    let deferred = later.iter().any(|(b, ..)| b == binding);
                                    let name = deferred.then(|| b.body.bindings[*binding].name);
                                    (place.clone(), name)
                                })
                                .collect(),
                            fixed: now
                                .iter()
                                .map(|(binding, _, _)| b.binding_locals[*binding])
                                .collect(),
                        });
                        b.guard_bindings.truncate(outer);
                        for (binding, _, _) in &later {
                            b.guard_places.remove(*binding);
                        }
                        // What the guard saw is bound again if another
                        // way of matching is tried.
                        b.current = Some(failed);
                        let guard_end = b.scopes.last().expect("arm scope").locals.len();
                        for i in (guard_start..guard_end).rev() {
                            let (local, origin) = b.scopes.last().expect("arm scope").locals[i];
                            b.end_local(local, origin, true, true, guard_range);
                        }
                        if guard_start != guard_end {
                            let scope = b.scopes.last_mut().expect("arm scope");
                            guard_scopes.push(scope.locals.split_off(guard_start));
                        }
                        for &(binding, _, _) in &now {
                            let local = b.binding_locals[binding];
                            let block = b.block();
                            b.blocks[block.index()].0.push(Statement {
                                kind: StatementKind::StorageDead(local),
                                range: guard_range,
                            });
                        }
                        b.goto(exit.resume, guard_range);
                        b.current = Some(pass);
                        // The place matched stays borrowed until the guard
                        // passes, whether the arm uses it or not.
                        if let PatPlace::Place(place) = &place
                            && (!tested.is_empty() || exit.binds.iter().any(|b| b.2.is_none()))
                        {
                            b.blocks[pass.index()].0.push(Statement {
                                kind: StatementKind::PlaceMention(place.clone()),
                                range: guard_range,
                            });
                        }
                        for (binding, arm_local, guard_local) in guard_locals {
                            b.binding_locals.insert(binding, arm_local);
                            let block = b.block();
                            b.blocks[block.index()].0.push(Statement {
                                kind: StatementKind::StorageDead(guard_local),
                                range: guard_range,
                            });
                        }
                        b.bind_all(&later, at);
                        for &(binding, ref place, by_ref) in &now {
                            if by_ref == Some(Mutability::Mut) {
                                b.bind(binding, place.clone(), by_ref, at);
                            }
                        }
                    } else {
                        b.bind_all(&exit.binds, at);
                    }
                    b.goto(body, range);
                }
                if !guard_scopes.is_empty() {
                    b.merge_guard_scopes(first_guard_binding, guard_scopes);
                }
                b.current = Some(body);
                // Arm temporaries drop before its pattern bindings. In older
                // editions this also bounds the tail of a block arm.
                b.scoped(ScopeKind::Temps, range, |b| {
                    b.value_depth = 1;
                    b.lower_into(arm.body, dest);
                });
            });
            self.goto(join, range);
            self.current = Some(next);
        }
        // Exhaustive: no value gets here.
        self.terminate(TerminatorKind::Unreachable, range);
        self.check_guards(&guards, &tested);
        self.current = Some(join);
    }

    /// Group a leading run of distinct integer literals, without
    /// effectful guards. [`crate::switches`] groups the tests of enums.
    pub(super) fn lower_switch_match_prefix<'a>(
        &mut self,
        arms: &'a [MatchArm],
        place: &PatPlace,
        dest: &Place,
        join: BasicBlock,
        at: TextRange,
        range: TextRange,
    ) -> &'a [MatchArm] {
        const MIN_ARMS: usize = 16;
        if arms.len() < MIN_ARMS {
            return arms;
        }
        let derefs = self.types.pat_derefs.get(arms[0].pat).copied().unwrap_or(0);
        let scrutinee = (0..derefs).fold(place.clone(), |place, _| place.deref());
        let TyKind::Int(int) = self.pat_place_ty(&scrutinee).kind() else {
            return arms;
        };
        if int.bits() > 64 {
            return arms;
        }
        let mut cases = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for arm in arms {
            if arm.guard.is_some_and(|guard| {
                !matches!(self.body.exprs[guard], Expr::Literal(Literal::Bool(true)))
            }) || self.types.pat_derefs.get(arm.pat).copied().unwrap_or(0) != derefs
            {
                break;
            }
            let pattern = self
                .types
                .resolved_patterns
                .get(arm.pat)
                .unwrap_or(&self.body.pats[arm.pat]);
            let value = match *pattern {
                Pat::Expr(expr)
                    if let Expr::Literal(Literal::Int { value, .. }) = self.body.exprs[expr]
                        && value <= int.max() =>
                {
                    value
                }
                _ => break,
            };
            if !seen.insert(value) {
                break;
            }
            cases.push(value);
        }
        if cases.len() < MIN_ARMS {
            return arms;
        }
        let place = self.resolve(scrutinee, at);
        let otherwise = self.new_block();
        let targets: Vec<_> = cases
            .into_iter()
            .map(|value| (value, self.new_block()))
            .collect();
        self.terminate(
            TerminatorKind::SwitchInt {
                discr: Operand::Copy(place),
                targets: targets.clone(),
                otherwise,
                variants: None,
            },
            at,
        );
        for (arm, &(_, block)) in arms.iter().zip(&targets) {
            self.current = Some(block);
            self.scoped(ScopeKind::Block, range, |b| {
                b.scoped(ScopeKind::Temps, range, |b| {
                    b.value_depth = 1;
                    b.lower_into(arm.body, dest);
                });
            });
            self.goto(join, range);
        }
        self.current = Some(otherwise);
        &arms[targets.len()..]
    }

    /// Whether a condition is or has a `let`, in a chain of `&&`.
    pub(super) fn has_let(&self, expr: ExprId) -> bool {
        match self.body.exprs[expr] {
            Expr::Let { .. } => true,
            Expr::Binary {
                op: BinaryOp::Logic(LogicOp::And),
                lhs,
                rhs,
            } => self.has_let(lhs) || self.has_let(rhs),
            _ => false,
        }
    }

    /// An `if` whose condition has `let`s. Their scrutinees'
    /// temporaries, and their bindings, live through the `then` branch,
    /// and are dropped before the `else` branch runs, as in edition
    /// 2024.
    pub(super) fn lower_if_let(
        &mut self,
        condition: ExprId,
        then_branch: ExprId,
        else_branch: Option<ExprId>,
        dest: &Place,
        range: TextRange,
        legacy: bool,
    ) {
        let depth = self.scopes.len();
        for kind in [ScopeKind::Temps, ScopeKind::Block] {
            self.scopes.push(Scope {
                kind,
                locals: Vec::new(),
                operands: Vec::new(),
                bindings: Vec::new(),
            });
        }
        let then_block = self.new_block();
        let leave = self.new_block();
        let join = self.new_block();
        let saved = if legacy {
            self.temporary_scope_override
                .replace((self.scopes.len(), depth))
        } else {
            self.temporary_scope_override
        };
        self.lower_condition(condition, then_block, leave);
        self.temporary_scope_override = saved;
        self.current = Some(then_block);
        // The branch's tail temporaries drop before the condition's
        // bindings, even when pre-2024 block tails extend past their own
        // block's locals.
        self.scoped(ScopeKind::Temps, range, |b| b.lower_into(then_branch, dest));
        self.leave_scopes(depth, true, range);
        self.goto(join, range);
        self.current = Some(leave);
        if !legacy {
            self.leave_scopes(depth, true, range);
            self.pop_scopes(depth);
        }
        match else_branch {
            Some(else_branch) => self.lower_into(else_branch, dest),
            None => self.assign_unit(dest, range),
        }
        if legacy {
            self.leave_scopes(depth, true, range);
            self.pop_scopes(depth);
        }
        self.goto(join, range);
        self.current = Some(join);
    }

    /// Goes to `then` if `cond` holds, binding its `let`s' bindings,
    /// else to `otherwise`.
    pub(super) fn lower_condition(
        &mut self,
        cond: ExprId,
        then: BasicBlock,
        otherwise: BasicBlock,
    ) {
        let range = self.range(cond);
        match self.body.exprs[cond] {
            Expr::Let { pat, expr } => {
                let at = self.range(expr);
                let place = self.pat_place(expr);
                self.declare_bindings(pat);
                for exit in self.test(pat, place, otherwise, at) {
                    self.current = Some(exit.block);
                    self.bind_all(&exit.binds, at);
                    self.goto(then, range);
                }
            }
            Expr::Binary {
                op: BinaryOp::Logic(LogicOp::And),
                lhs,
                rhs,
            } if self.has_let(cond) => {
                let middle = self.new_block();
                self.lower_condition(lhs, middle, otherwise);
                self.current = Some(middle);
                self.lower_condition(rhs, then, otherwise);
            }
            _ => {
                let value = self.scoped(ScopeKind::Temps, range, |b| b.lower_operand(cond));
                self.terminate(
                    TerminatorKind::SwitchInt {
                        discr: value,
                        targets: vec![(0, otherwise)],
                        otherwise: then,
                        variants: None,
                    },
                    range,
                );
            }
        }
    }
}
