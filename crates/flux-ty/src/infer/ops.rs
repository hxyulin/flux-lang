//! Binary/unary operator inference, trait overloading, and assignment places.

use super::*;

impl Ctx<'_> {
    pub(super) fn infer_binary(
        &mut self,
        id: ExprId,
        op: BinaryOp,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Ty {
        match op {
            BinaryOp::Logic(_) => {
                let mut lhs_diverges = false;
                for operand in [lhs, rhs] {
                    let ty = self.infer_expr(operand);
                    self.coerce(ty, Ty::BOOL, operand);
                    // `lhs` may decide without `rhs`.
                    if operand == lhs {
                        lhs_diverges = self.diverges;
                    }
                }
                self.diverges = lhs_diverges;
                Ty::BOOL
            }
            BinaryOp::Cmp(_) => {
                let ty = self.infer_expr(lhs);
                // Select the nominal operand's comparison contract before
                // its RHS constructor is inferred. Its arguments are then
                // ordinary coercion sites, rather than an already-built ADT.
                if matches!(self.shallow(ty).kind(), TyKind::Adt(..)) {
                    let rhs_expected = self.new_var(false, self.range(rhs));
                    if let Some(result) = self.overload(id, op, ty, (rhs, rhs_expected)) {
                        self.expect(rhs, rhs_expected);
                        let actual = self.infer_expr(rhs);
                        self.coerce(actual, rhs_expected, rhs);
                        self.select_obligations();
                        return result;
                    }
                }
                let rhs_ty = self.infer_expr(rhs);
                if let Some(ty) = self.overload(id, op, ty, (rhs, rhs_ty)) {
                    return ty;
                }
                if self.is_primitive_operand(ty)
                    || matches!(self.shallow(ty).kind(), TyKind::RawPtr(..))
                {
                    self.coerce(rhs_ty, ty, rhs);
                }
                if matches!(self.shallow(ty).kind(), TyKind::RawPtr(..))
                    && self.const_context.is_some()
                {
                    self.error(
                        self.range(id),
                        "pointers cannot be reliably compared during const eval",
                    );
                }
                self.deferred.push(Deferred::Binary {
                    expr: id,
                    op,
                    ty,
                    rhs: rhs_ty,
                });
                Ty::BOOL
            }
            BinaryOp::Arith(arith) => self.infer_arith(id, op, arith, lhs, rhs),
            BinaryOp::Assign(arith) => {
                let previous = self.union_write;
                if arith.is_none() {
                    self.union_write = Some(lhs);
                }
                let ty = self.infer_expr(lhs);
                self.union_write = previous;
                if arith.is_none() {
                    // Field/index autodereferences are known only after the
                    // left expression has been inferred.
                    self.check_place(id, lhs, true);
                }
                self.mutable_place(lhs, true, self.range(id));
                match arith {
                    None => {
                        self.expect(rhs, ty);
                        let rhs_ty = self.infer_expr(rhs);
                        self.coerce(rhs_ty, ty, rhs);
                    }
                    Some(arith) => {
                        self.infer_arith(id, op, arith, lhs, rhs);
                        // An overloaded one borrows `lhs` mutably, which
                        // the borrow check checks.
                        if self.overloads.get(id).is_none() {
                            self.check_place(id, lhs, false);
                        }
                    }
                }
                Ty::UNIT
            }
        }
    }

    /// `lhs op rhs` where `lhs` is a struct, a generic parameter, an
    /// associated type or a reference, or an integer or `bool` with a
    /// reference on the right: a call of the method of the operator's
    /// trait (`Add::add`, `PartialEq::eq`, `AddAssign::add_assign`), whose
    /// bound `L: Add<R>` is an obligation, with the type of the result;
    /// `None` for the built-in operators. As in rustc, the right operand
    /// is checked against what the `impl` block selected says it is.
    pub(super) fn overload(
        &mut self,
        id: ExprId,
        op: BinaryOp,
        lhs: Ty,
        (rhs, rhs_ty): (ExprId, Ty),
    ) -> Option<Ty> {
        let operand = self.shallow(lhs);
        // Tuples compare through `core`'s impls (`()` built in), and
        // have no others, reported as for structs. An unresolved associated
        // output also needs a trait goal: builtin operand coercion would bind
        // it before the producing operator has selected its implementation.
        let overloadable =
            matches!(
                operand.kind(),
                TyKind::Adt(..)
                    | TyKind::Param(_)
                    | TyKind::Alias(_)
                    | TyKind::Opaque(_)
                    | TyKind::Ref(..)
                    | TyKind::Array(..)
                    | TyKind::Slice(_)
                    | TyKind::Str
                    | TyKind::CStr
                    | TyKind::Tuple([_, ..])
            ) || matches!((operand.kind(), op), (TyKind::FnPtr(_), BinaryOp::Cmp(_)))
                || matches!(operand.kind(), TyKind::Infer(var) if self.general_var(var));
        let op_range = self.source_map.ops.get(id).copied().unwrap_or_default();
        if let BinaryOp::Cmp(_) = op
            && let Some(message) = self.cmp_ref_error(op, operand, rhs_ty)
        {
            self.error(op_range, message);
            return Some(Ty::BOOL);
        }
        // `core` does not compare pointers yet, by reference either.
        if let (BinaryOp::Cmp(_), TyKind::Ref(..)) = (op, operand.kind()) {
            let mut leaf = operand;
            while let TyKind::Ref(_, pointee) = leaf.kind() {
                leaf = self.shallow(pointee);
            }
            if let TyKind::RawPtr(..) = leaf.kind() {
                self.error(self.range(id), "comparing pointers is not supported yet");
                return Some(Ty::BOOL);
            }
        }
        // `1 + &2` and `x += &1`, through `core`'s `impl Add<&i32> for
        // i32`. A comparison wants the same type on both sides.
        let primitive = matches!(
            operand.kind(),
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool
        ) || matches!(operand.kind(), TyKind::Infer(var) if self.unknown(var).0 || self.float_var(var));
        let reference_rhs = primitive
            && !matches!(op, BinaryOp::Cmp(_))
            && matches!(self.shallow(rhs_ty).kind(), TyKind::Ref(..));
        if !overloadable && !reference_rhs {
            // An integer or `bool` on the left and another type on the
            // right: no `impl` block of `core`'s takes it.
            let other = match self.shallow(rhs_ty).kind() {
                TyKind::Adt(..) | TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) => true,
                TyKind::Char => operand != Ty::CHAR,
                _ => false,
            };
            let primitive = self.is_primitive_operand(operand) && operand != Ty::ERROR;
            // Unless the program implements it: `impl Add<S> for i32`.
            if other
                && primitive
                && let Some((t, function)) = self.lang_fn(op)
                && self.probe(|cx| cx.may_hold(lhs, t, Some(&[rhs_ty]), 0))
            {
                let range = match op {
                    BinaryOp::Assign(_) => self.range(id),
                    _ => op_range,
                };
                let trait_ref = crate::TraitRef {
                    trait_: t,
                    name: self.items.traits[t].name,
                    args: Ty::list(&[rhs_ty]),
                };
                self.register(
                    trait_ref.with_self(lhs),
                    range,
                    solve::ObligationKind::Bound,
                );
                self.overloads.insert(id, (function, vec![lhs, rhs_ty]));
                self.select_obligations();
                return Some(match op {
                    BinaryOp::Cmp(_) => Ty::BOOL,
                    BinaryOp::Assign(_) => Ty::UNIT,
                    _ => self.output(trait_ref, lhs, range),
                });
            }
            if other && primitive && !matches!(op, BinaryOp::Assign(_)) {
                let (l, r) = (self.describe(lhs), self.describe(rhs_ty));
                let message = match op {
                    BinaryOp::Cmp(_) => format!("can't compare `{l}` with `{r}`"),
                    _ => binary_error(op, &l, &r),
                };
                self.error(op_range, message);
                return Some(match op {
                    BinaryOp::Cmp(_) => Ty::BOOL,
                    _ => Ty::ERROR,
                });
            }
            // Two integer types: `core` has no `impl Add<u8> for i32`.
            if let (Some(a), Some(b), BinaryOp::Arith(arith)) =
                (operand.as_int(), self.shallow(rhs_ty).as_int(), op)
                && a != b
                && !matches!(arith, ArithOp::Shl | ArithOp::Shr)
            {
                let (l, r) = (self.describe(lhs), self.describe(rhs_ty));
                self.error(op_range, binary_error(op, &l, &r));
            }
            return None;
        }
        let result = match op {
            BinaryOp::Cmp(_) => Ty::BOOL,
            BinaryOp::Assign(_) => Ty::UNIT,
            _ => Ty::ERROR,
        };
        // `&a == &b` compares `a` with `b`. `&a < &b` does too, but
        // `core`'s one `impl PartialOrd<&B> for &A` says first what `b`
        // must be, as in rustc.
        let (mut lhs_cmp, mut rhs_cmp) = (lhs, rhs_ty);
        if let (BinaryOp::Cmp(CmpOp::Eq | CmpOp::Ne), TyKind::Ref(_, a), TyKind::Ref(_, b)) =
            (op, operand.kind(), self.shallow(rhs_ty).kind())
            && !self.compares_references(operand, a, rhs_ty, b)
        {
            (lhs_cmp, rhs_cmp) = (a, b);
            self.compared_refs.insert(id, ());
        }
        let Some((t, function)) = self.lang_fn(op) else {
            let (lhs, rhs) = (self.describe(lhs), self.describe(rhs_ty));
            self.error(op_range, binary_error(op, &lhs, &rhs));
            return Some(result);
        };
        // Reported if not: its result is then an error.
        let holds = self.may_implement(lhs_cmp, t);
        // rustc reports a compound assignment whose trait the left side
        // does not implement at all (E0368) at the whole expression, and
        // other unmet operators (E0369, E0277) at the operator.
        let range = match op {
            BinaryOp::Assign(_) if !holds => self.range(id),
            _ => op_range,
        };
        // `&a == &b` where `a` has some `PartialEq`: through `core`'s
        // `impl PartialEq<&B> for &A where A: PartialEq<B>`, whose bound
        // is what fails.
        if holds && lhs_cmp != lhs {
            let trait_ref = crate::TraitRef {
                trait_: t,
                name: self.items.traits[t].name,
                args: Ty::list(&[rhs_cmp]),
            };
            self.register(
                trait_ref.with_self(lhs_cmp),
                range,
                solve::ObligationKind::Bound,
            );
            self.overloads
                .insert(id, (function, vec![lhs_cmp, rhs_cmp]));
            self.select_obligations();
            self.builtin_operands(op, lhs, (rhs, rhs_ty));
            return Some(result);
        }
        let r = self.new_var(false, self.range(rhs));
        // An array with a slice, or the reverse: the right side is what
        // it is, as the compiler's impls for them say.
        if self.array_slice_eq(lhs, rhs_ty) {
            self.unify(r, rhs_ty);
        }
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: Ty::list(&[r]),
        };
        // With no `impl` block for the left operand at all, rustc reports
        // the operator (E0369, E0368); with some, the unmet bound (E0277),
        // in the words of its trait's `on_unimplemented`.
        let kind = if holds {
            solve::ObligationKind::Bound
        } else {
            solve::ObligationKind::Operator {
                op: solve::Op::Binary(op),
                lhs,
                rhs: rhs_ty,
            }
        };
        self.register(trait_ref.with_self(lhs_cmp), range, kind);
        self.select_obligations();
        if matches!(self.shallow(r).kind(), TyKind::Infer(_)) {
            self.unify(r, rhs_cmp);
        } else if rhs_cmp == rhs_ty {
            self.coerce(rhs_ty, r, rhs);
        } else if !self.unify(r, rhs_cmp) {
            let range = self.range(rhs);
            self.mismatch(Ty::new(TyKind::Ref(Mutability::Not, r)), rhs_ty, range);
        }
        let mut args = vec![lhs_cmp, r];
        if let (BinaryOp::Cmp(_), TyKind::Ref(_, a), TyKind::Ref(_, b)) =
            (op, self.shallow(lhs).kind(), self.shallow(r).kind())
            && !self.compares_references(lhs, a, r, b)
        {
            args = vec![a, b];
            self.compared_refs.insert(id, ());
        }
        self.overloads.insert(id, (function, args));
        self.select_obligations();
        // With the right operand's type the trait wants, as rustc does.
        let builtin = self.builtin_operands(op, lhs, (rhs, r));
        let BinaryOp::Arith(_) = op else {
            return Some(result);
        };
        if builtin.is_some() {
            return builtin;
        }
        // An unmet bound (reported) has no `Output`.
        let met = holds && {
            let (lhs_cmp, r) = (self.known(lhs_cmp), self.known(r));
            self.probe(|cx| cx.may_hold(lhs_cmp, t, Some(&[r]), 0))
        };
        Some(if met {
            self.output(trait_ref, lhs, range)
        } else {
            result
        })
    }

    /// Whether references `lhs` to `a` and `rhs` to `b` are equal by an
    /// `impl PartialEq<&B> for &A` of their own, not by `core`'s, which
    /// needs `A: PartialEq<B>`.
    pub(super) fn compares_references(&mut self, lhs: Ty, a: Ty, rhs: Ty, b: Ty) -> bool {
        let Some(&eq) = self.items.lang_traits.get(&Symbol::intern("eq")) else {
            return false;
        };
        !self.probe(|cx| cx.may_hold(a, eq, Some(&[b]), 0))
            && self.probe(|cx| cx.may_hold(lhs, eq, Some(&[rhs]), 0))
    }

    /// rustc's `enforce_builtin_binop_types`: where the operands of an
    /// operator are, past one shared reference each, both integers (or
    /// both `bool`s for `&`, `|` and `^`, or scalars for `==` and `!=`),
    /// they must have the same type, except for shifts, as the built-in
    /// operator's do, and the result has the left one's type. A mismatch
    /// is E0308 at the right operand, besides the unmet trait bound
    /// (`&i32 + u8` is both). That type, for arithmetic.
    pub(super) fn builtin_operands(
        &mut self,
        op: BinaryOp,
        lhs: Ty,
        (rhs, rhs_ty): (ExprId, Ty),
    ) -> Option<Ty> {
        let peel = |cx: &mut Self, ty: Ty| match cx.shallow(ty).kind() {
            TyKind::Ref(Mutability::Not, pointee) => cx.shallow(pointee),
            _ => cx.shallow(ty),
        };
        let (l, r) = (peel(self, lhs), peel(self, rhs_ty));
        let integral = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Int(_) => true,
            TyKind::Infer(var) => cx.unknown(var).0,
            _ => false,
        };
        let both_integral = integral(self, l) && integral(self, r);
        let floating = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Float(_) => true,
            TyKind::Infer(v) => cx.float_var(v),
            _ => false,
        };
        let both_float = floating(self, l) && floating(self, r);
        let same = match op {
            BinaryOp::Arith(ArithOp::Shl | ArithOp::Shr)
            | BinaryOp::Assign(Some(ArithOp::Shl | ArithOp::Shr)) => {
                return both_integral.then_some(l);
            }
            BinaryOp::Arith(arith) | BinaryOp::Assign(Some(arith)) => {
                let bitwise = matches!(arith, ArithOp::BitAnd | ArithOp::BitOr | ArithOp::BitXor);
                both_integral
                    || (!bitwise && both_float)
                    || (bitwise && l == Ty::BOOL && r == Ty::BOOL)
            }
            BinaryOp::Cmp(_) => {
                let scalar = |cx: &mut Self, ty: Ty| {
                    integral(cx, ty)
                        || floating(cx, ty)
                        || matches!(ty.kind(), TyKind::Bool | TyKind::Char | TyKind::RawPtr(..))
                };
                scalar(self, l) && scalar(self, r)
            }
            _ => false,
        };
        if !same {
            return None;
        }
        if !self.unify(l, r) {
            let range = self.range(rhs);
            self.mismatch(l, r, range);
        }
        Some(l)
    }

    /// The trait of operator `op` and its method: `Add` and `Add::add`.
    pub(super) fn lang_fn(&self, op: BinaryOp) -> Option<(flux_hir::TraitId, FunctionId)> {
        let (lang, method) = lang_method(op)?;
        let t = *self.items.lang_traits.get(&Symbol::intern(lang))?;
        let f = self.items.traits[t].function(self.items, Symbol::intern(method))?;
        Some((t, f))
    }

    /// Whether `lhs == rhs` is one of the compiler's comparisons of an
    /// array with a slice or a reference to one, either way round.
    pub(super) fn array_slice_eq(&mut self, lhs: Ty, rhs: Ty) -> bool {
        let (lhs, rhs) = (self.shallow_ref(lhs), self.shallow_ref(rhs));
        !matches!(
            (lhs.kind(), rhs.kind()),
            (TyKind::Array(..), TyKind::Array(..))
        ) && array_eq_elems(lhs, rhs).is_some()
    }

    /// rustc's error for comparing `lhs` with `rhs` where `core`'s impls
    /// for references cannot apply: a reference with something else
    /// ("can't compare `&S` with `S`", or E0369 if the referent has no
    /// `PartialEq` at all), or an integer of unknown type with a
    /// reference, which rustc names by its fallback type.
    pub(super) fn cmp_ref_error(&mut self, op: BinaryOp, lhs: Ty, rhs: Ty) -> Option<String> {
        let rhs = self.shallow(rhs);
        let unknown = |cx: &mut Self, ty: Ty| match ty.kind() {
            TyKind::Infer(var) => Some(cx.unknown(var).0),
            _ => None,
        };
        let is_ref = |ty: Ty| matches!(ty.kind(), TyKind::Ref(..));
        let eq = *self.items.lang_traits.get(&Symbol::intern("eq"))?;
        let equality = matches!(op, BinaryOp::Cmp(CmpOp::Eq | CmpOp::Ne));
        // A reference to a slice with an array: `s == [1, 2]`.
        if self.array_slice_eq(lhs, rhs) {
            return None;
        }
        // An impl for the reference itself: `alloc`'s `&str == String`.
        if equality
            && is_ref(lhs)
            && !is_ref(rhs)
            && !matches!(rhs.kind(), TyKind::Infer(var) if self.general_var(var))
            && self.probe(|cx| cx.may_hold(lhs, eq, Some(&[rhs]), 0))
        {
            return None;
        }
        match lhs.kind() {
            TyKind::Ref(_, pointee)
                if equality && !is_ref(rhs) && unknown(self, rhs) != Some(false) =>
            {
                if rhs == Ty::ERROR || pointee == Ty::ERROR {
                    return None;
                }
                let (l, r) = (self.describe(lhs), self.describe(rhs));
                Some(if self.may_implement(pointee, eq) {
                    format!("can't compare `{l}` with `{r}`")
                } else {
                    binary_error(op, &l, &r)
                })
            }
            TyKind::Infer(_) if unknown(self, lhs) == Some(true) && is_ref(rhs) => {
                Some(format!("can't compare `i32` with `{}`", self.describe(rhs)))
            }
            _ => None,
        }
    }

    /// `-a` or `!a` where `a` is a struct, a generic parameter, an
    /// associated type or a reference: `Neg::neg(a)` or `Not::not(a)`.
    pub(super) fn overload_unary(&mut self, id: ExprId, op: UnaryOp, ty: Ty) -> Option<Ty> {
        if !matches!(
            self.shallow(ty).kind(),
            TyKind::Adt(..)
                | TyKind::Param(_)
                | TyKind::Alias(_)
                | TyKind::Opaque(_)
                | TyKind::Ref(..)
        ) {
            return None;
        }
        let range = self.range(id);
        let (lang, method, text) = match op {
            UnaryOp::Neg => ("neg", "neg", "-"),
            UnaryOp::Not => ("not", "not", "!"),
            UnaryOp::Deref => return None,
        };
        let found = self
            .items
            .lang_traits
            .get(&Symbol::intern(lang))
            .and_then(|&t| {
                Some((
                    t,
                    self.items.traits[t].function(self.items, Symbol::intern(method))?,
                ))
            });
        let Some((t, function)) = found else {
            let ty = self.describe(ty);
            self.error(
                range,
                format!("cannot apply unary operator `{text}` to type `{ty}`"),
            );
            return Some(Ty::ERROR);
        };
        let holds = self.may_implement(ty, t);
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: &[],
        };
        self.register(
            trait_ref.with_self(ty),
            range,
            solve::ObligationKind::Operator {
                op: solve::Op::Unary(op),
                lhs: ty,
                rhs: ty,
            },
        );
        self.overloads.insert(id, (function, vec![ty]));
        self.select_obligations();
        Some(if holds {
            self.output(trait_ref, ty, range)
        } else {
            Ty::ERROR
        })
    }

    /// `<ty as Tr>::Output`, normalized.
    pub(super) fn output(&mut self, trait_ref: crate::TraitRef, ty: Ty, range: TextRange) -> Ty {
        let alias =
            flux_solve::traits::alias_of(self.items, trait_ref, ty, Symbol::intern("Output"));
        self.normalize(Ty::alias(alias), range)
    }

    /// Whether the operators on a left operand of type `ty` are the
    /// built-in ones, whose right operand has the same type. Other types'
    /// operators come from traits, which say what the right operand is.
    pub(super) fn is_primitive_operand(&mut self, ty: Ty) -> bool {
        !matches!(
            self.shallow(ty).kind(),
            TyKind::Ref(..)
                | TyKind::Adt(..)
                | TyKind::Closure(..)
                | TyKind::Tuple([_, ..])
                | TyKind::RawPtr(..)
        )
    }

    /// `lhs op rhs` for an arithmetic or bitwise `op`, also the compound
    /// assignment `lhs op= rhs` (then `lhs` was already inferred).
    pub(super) fn infer_arith(
        &mut self,
        id: ExprId,
        op: BinaryOp,
        arith: ArithOp,
        lhs: ExprId,
        rhs: ExprId,
    ) -> Ty {
        let ty = match self.expr_types.get(lhs) {
            Some(&ty) => ty,
            None => self.infer_expr(lhs),
        };
        let rhs_ty = self.infer_expr(rhs);
        if let Some(ty) = self.overload(id, op, ty, (rhs, rhs_ty)) {
            return ty;
        }
        if matches!(arith, ArithOp::Shl | ArithOp::Shr) {
            self.deferred.push(Deferred::ShiftAmount {
                expr: rhs,
                ty: rhs_ty,
            });
        } else if self.is_primitive_operand(ty) {
            self.coerce(rhs_ty, ty, rhs);
        } else {
            // A trait would give the result's type; the deferred check
            // reports the operator.
            self.deferred.push(Deferred::Binary {
                expr: id,
                op,
                ty,
                rhs: rhs_ty,
            });
            return Ty::ERROR;
        }
        self.deferred.push(Deferred::Binary {
            expr: id,
            op,
            ty,
            rhs: rhs_ty,
        });
        ty
    }

    /// The left side of an assignment must be a local or a field of one;
    /// a local without `mut` only if it was declared without a value
    /// (`let x; x = 1;`). Assignments to fields are checked with
    /// initialization, in MIR.
    pub(super) fn check_place(&mut self, assignment: ExprId, lhs: ExprId, plain: bool) {
        self.mutable_place(lhs, true, self.range(assignment));
        match self.body.exprs[lhs] {
            Expr::Field { .. }
            | Expr::Index { .. }
            | Expr::Unary {
                op: UnaryOp::Deref, ..
            } => {
                // A field or element of a local, or anything behind a
                // pointer.
                let mut base = lhs;
                loop {
                    match self.body.exprs[base] {
                        Expr::Field { expr, .. } => {
                            // A call returning a reference (or a Deref owner)
                            // supplies a place behind its implicit dereference.
                            // MIR checks whether that place is mutable.
                            if self.field_derefs.get(base).is_some() {
                                return;
                            }
                            base = expr;
                        }
                        Expr::Index { base: inner, .. } => {
                            // Behind a pointer, or what `index_mut`
                            // returns a reference to.
                            if self.field_derefs.get(base).is_some()
                                || self.overloads.get(base).is_some()
                            {
                                return;
                            }
                            base = inner;
                        }
                        Expr::Unary {
                            op: UnaryOp::Deref, ..
                        } => return,
                        _ => break,
                    }
                }
                if !matches!(
                    self.body.exprs[base],
                    Expr::Path(Res::Local(_) | Res::Static(_) | Res::Err) | Expr::Missing
                ) {
                    self.error(
                        self.range(lhs),
                        "assigning to fields of temporaries is not supported yet",
                    );
                }
            }
            // A binding outside the closure being inferred is captured;
            // the borrow checker checks what the closure does with it.
            Expr::Path(Res::Local(binding))
                if self
                    .closure_locals
                    .last()
                    .is_some_and(|locals| !locals.contains(&binding)) => {}
            Expr::Path(Res::Local(binding)) => {
                let data = &self.body.bindings[binding];
                let first_assignment = plain && self.uninit_bindings.contains(&binding);
                if !data.mutable && !first_assignment {
                    let name = data.name;
                    let is_param = self.body.lists[self.body.params]
                        .iter()
                        .any(|&p| matches!(self.body.pats[p], Pat::Bind { binding: b, .. } if b == binding));
                    let message = if is_param {
                        format!("cannot assign to immutable argument `{name}`")
                    } else {
                        format!("cannot assign twice to immutable variable `{name}`")
                    };
                    self.error(self.range(assignment), message);
                }
            }
            // Checked with borrows: only a `static mut` may be assigned.
            Expr::Path(Res::Static(_) | Res::Err) | Expr::Missing => {}
            _ => self.error(self.range(lhs), "invalid left-hand side of assignment"),
        }
    }

    /// Whether `expr` is a `static mut` or a field of one.
    pub(super) fn in_static_mut(&self, expr: ExprId) -> bool {
        match self.body.exprs[expr] {
            Expr::Path(Res::Static(c)) => self.items.consts[c].is_static_mut(),
            Expr::Field { expr, .. } => self.in_static_mut(expr),
            _ => false,
        }
    }

    /// Reports a reference to a `static mut` made by `expr`, as edition
    /// 2024's deny-by-default `static_mut_refs` lint does.
    pub(super) fn static_mut_ref(&mut self, expr: ExprId, mutable: bool) {
        if self.expression_edition(expr) != flux_syntax::Edition::E2024 {
            return;
        }
        let what = if mutable { "mutable" } else { "shared" };
        let message = format!("creating a {what} reference to mutable static");
        self.lint(expr, "static_mut_refs", self.range(expr), message);
    }
}
