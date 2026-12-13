//! Pattern type inference and binding mode checks.

use super::*;

impl Ctx<'_> {
    // Patterns.

    /// Checks `pat` against a value of type `expected` and gives its
    /// bindings their types; `uninit` for a `let` without a value.
    pub(super) fn check_pat(&mut self, pat: PatId, expected: Ty, uninit: bool) {
        self.check_pat_in(pat, expected, BindingMode::Move, uninit);
    }

    /// Checks `pat` against a value of type `expected`, binding by
    /// `mode` unless a binding says otherwise. Patterns that are not
    /// bindings, wildcards or reference patterns see through references
    /// (`Some(x)` matching a `&Option<i32>`), and then bind by reference.
    pub(super) fn check_pat_in(
        &mut self,
        pat: PatId,
        expected: Ty,
        mode: BindingMode,
        uninit: bool,
    ) {
        let (body, items) = (self.body, self.items);
        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
        // A pattern constrains the selected value, not an unresolved spelling
        // of its associated type. The normalizer preserves abstract caller
        // projections and registers pending obligations for inferred inputs.
        let expected = self.normalize(expected, range);
        let legacy = self
            .source_map
            .pat_editions
            .get(pat)
            .copied()
            .unwrap_or_else(|| items.edition(self.module))
            != flux_syntax::Edition::E2024;
        // Named string constants have the same reference-pattern behavior as
        // string literals. Infer the path once before deciding whether to peel.
        let path_ty = match body.pats[pat] {
            Pat::Expr(e) if matches!(body.exprs[e], Expr::Path(_)) => {
                self.const_pats.insert(e);
                Some(self.infer_expr(e))
            }
            _ => None,
        };
        let (resolved, constructor_ty) = match body.pats[pat] {
            Pat::ProjectedVariant {
                owner,
                name,
                fields,
            } => {
                let (pattern, ty) = self.projected_variant_pattern(owner, name, fields, range);
                (Some(pattern), Some(ty))
            }
            Pat::Expr(expr)
                if let Some(&(strukt, variant)) = self.associated_variants.get(expr)
                    && let Some(ty) = path_ty =>
            {
                self.const_pats.remove(&expr);
                self.check_projected_pattern_regions(ty, range);
                (Some(Pat::Unit(strukt, variant)), Some(ty))
            }
            _ => (None, None),
        };
        if let Some(pattern) = &resolved {
            self.resolved_patterns.insert(pat, pattern.clone());
        }
        let pattern = resolved.as_ref().unwrap_or(&body.pats[pat]);
        let string_constant = path_ty == Some(Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)));
        let slice_constant = path_ty.and_then(crate::slice_pattern_element).is_some();
        // Reference literals (`"a"`, `b"a"`) also match without peeling.
        let reference_literal = |e: ExprId| {
            matches!(
                body.exprs[e],
                Expr::Literal(Literal::Str(_) | Literal::ByteStr(_) | Literal::CStr(_))
            )
        };
        let sees_through = match *pattern {
            Pat::Expr(e) => !reference_literal(e) && !string_constant && !slice_constant,
            Pat::Tuple { .. }
            | Pat::Slice { .. }
            | Pat::TupleStruct { .. }
            | Pat::Record { .. }
            | Pat::Unit(..)
            | Pat::Range { .. } => true,
            _ => false,
        };
        let (expected, mode) =
            if sees_through && self.source_map.assignment_patterns.get(pat).is_none() {
                self.peel_refs(pat, expected, mode)
            } else {
                (expected, mode)
            };
        self.pat_types.insert(pat, expected);
        match pattern {
            Pat::Missing | Pat::Wild => {}
            Pat::Bind { binding, sub } => {
                let data = &body.bindings[*binding];
                let own = body.alt_by_ref.get(pat).copied().unwrap_or(data.by_ref);
                if !legacy && mode != BindingMode::Move && (own.is_some() || data.mutable) {
                    let message = if own.is_some() {
                        "cannot explicitly borrow within an implicitly-borrowing pattern"
                    } else {
                        "cannot mutably bind by value within an implicitly-borrowing pattern"
                    };
                    let at = TextRange::new(range.start(), (range.start() + 3).min(range.end()));
                    self.mode_errors.push((at, message));
                }
                let by_ref = match (own, mode) {
                    (Some(true), _) => Some(Mutability::Mut),
                    (Some(false), _) => Some(Mutability::Not),
                    (None, _) if legacy && data.mutable => None,
                    (None, BindingMode::Move) => None,
                    (None, BindingMode::Ref(m)) => Some(m),
                };
                let ty = match by_ref {
                    Some(m) => Ty::new(TyKind::Ref(m, expected)),
                    None => expected,
                };
                // A later alternative of an or-pattern binds the same.
                match self.binding_types.get(*binding).copied() {
                    Some(bound) => {
                        if !self.unify(bound, ty) {
                            self.mismatch(bound, ty, range);
                        }
                    }
                    None => {
                        self.binding_types.insert(*binding, ty);
                    }
                }
                if let Some(m) = by_ref {
                    self.pat_refs.insert(pat, m);
                }
                if uninit {
                    self.uninit_bindings.insert(*binding);
                }
                if let Some(sub) = sub {
                    self.check_pat_in(*sub, expected, mode, uninit);
                }
            }
            Pat::Ref {
                pat: inner,
                mutable,
            } => {
                if !legacy && mode != BindingMode::Move {
                    let at = TextRange::new(range.start(), (range.start() + 1).min(range.end()));
                    self.mode_errors.push((
                        at,
                        "cannot explicitly dereference within an implicitly-borrowing pattern",
                    ));
                }
                let m = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                let pointee = match self.shallow(expected).kind() {
                    TyKind::Ref(found, pointee) if found == m => pointee,
                    TyKind::Ref(..) => {
                        self.error(range, "mismatched types: types differ in mutability");
                        Ty::ERROR
                    }
                    TyKind::Infer(var) if self.general_var(var) => {
                        let pointee = self.new_var(false, range);
                        self.unify(expected, Ty::new(TyKind::Ref(m, pointee)));
                        pointee
                    }
                    TyKind::Error => Ty::ERROR,
                    _ => {
                        let expected = self.describe(expected);
                        let found = if *mutable { "&mut _" } else { "&_" };
                        self.error(
                            range,
                            format!("mismatched types: expected `{expected}`, found `{found}`"),
                        );
                        Ty::ERROR
                    }
                };
                self.check_pat_in(*inner, pointee, BindingMode::Move, uninit);
            }
            Pat::Or(alternatives) => {
                for &alt in self.body.lists[*alternatives].iter() {
                    self.check_pat_in(alt, expected, mode, uninit);
                }
            }
            Pat::Expr(expr) => {
                if let Expr::Unary { .. } = body.exprs[*expr] {
                    self.negated_pats.insert(*expr);
                }
                if let Expr::Literal(Literal::CStr(_)) = body.exprs[*expr] {
                    self.error(range, "c string literals in patterns are not supported yet");
                }
                // A string is compared with `<str as PartialEq>::eq`, a
                // call like an operator's.
                if (matches!(body.exprs[*expr], Expr::Literal(Literal::Str(_))) || string_constant)
                    && let Some((_, eq)) = self.lang_fn(BinaryOp::Cmp(CmpOp::Eq))
                {
                    self.overloads.insert(*expr, (eq, vec![Ty::STR, Ty::STR]));
                }
                if let Some(context) = self.const_context
                    && self.overloads.contains(*expr)
                {
                    self.const_operators.insert(*expr, context);
                }
                if let Expr::Path(_) = body.exprs[*expr] {
                    self.deferred.push(Deferred::ConstPat {
                        expr: *expr,
                        in_range: false,
                    });
                }
                let ty = path_ty.unwrap_or_else(|| self.infer_expr(*expr));
                // Byte literals are fixed arrays, but Rust also permits them
                // as exact-length patterns on shared byte slices. This is a
                // pattern relation, not a value coercion or reference peel.
                let byte_slice = matches!(body.exprs[*expr], Expr::Literal(Literal::ByteStr(_)))
                    && match self.shallow(expected).kind() {
                        TyKind::Ref(Mutability::Not, pointee) => match self.shallow(pointee).kind()
                        {
                            TyKind::Slice(elem) => self.unify(elem, Ty::int(IntTy::U8)),
                            _ => false,
                        },
                        _ => false,
                    };
                if !byte_slice && !self.unify(expected, ty) {
                    self.mismatch(expected, ty, range);
                }
            }
            Pat::Range { start, end, .. } => {
                for &end in start.iter().chain(end) {
                    if let Expr::Path(_) = body.exprs[end] {
                        self.const_pats.insert(end);
                        self.deferred.push(Deferred::ConstPat {
                            expr: end,
                            in_range: true,
                        });
                    }
                    let ty = self.infer_expr(end);
                    if !self.unify(expected, ty) {
                        self.mismatch(expected, ty, self.range(end));
                    }
                }
                self.deferred.push(Deferred::RangePat { pat, ty: expected });
            }
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                let count = prefix.len() + suffix.len();
                if matches!(self.shallow(expected).kind(), TyKind::Infer(var) if self.general_var(var))
                {
                    self.select_obligations();
                }
                let (elem, rest_ty) = match self.shallow(expected).kind() {
                    TyKind::Infer(var)
                        if slice.is_none() && self.general_var(var) && self.plain_let =>
                    {
                        // An exact pattern determines an array's length even
                        // before the element type is known, in a `let`
                        // without `else` only.
                        let elem = self.new_var(false, range);
                        let ty = Ty::array_of(elem, Ty::usize_value(count as u64));
                        self.unify(expected, ty);
                        (elem, Ty::ERROR)
                    }
                    TyKind::Array(elem, len) => {
                        if slice.is_none() && matches!(self.shallow(len).kind(), TyKind::Infer(_)) {
                            self.unify(len, Ty::usize_value(count as u64));
                        }
                        match self.shallow(len).as_usize() {
                            Some(n) if slice.is_none() && count != n as usize => {
                                self.error(
                                    range,
                                    format!(
                                        "pattern requires {count} element{} but array has {n}",
                                        plural(count)
                                    ),
                                );
                                (elem, Ty::ERROR)
                            }
                            Some(n) if count > n as usize => {
                                self.error(
                                range,
                                format!(
                                    "pattern requires at least {count} element{} but array has {n}",
                                    plural(count)
                                ),
                            );
                                (elem, Ty::ERROR)
                            }
                            Some(n) => {
                                let rest = Ty::usize_value(n - count as u64);
                                (elem, Ty::array_of(elem, rest))
                            }
                            None => {
                                self.error(
                                    range,
                                    "cannot pattern-match on an array without a fixed length",
                                );
                                (elem, Ty::ERROR)
                            }
                        }
                    }
                    TyKind::Slice(elem) => (elem, expected),
                    TyKind::Error => (Ty::ERROR, Ty::ERROR),
                    TyKind::Infer(var) if self.general_var(var) => {
                        self.error(range, "type annotations needed");
                        (Ty::ERROR, Ty::ERROR)
                    }
                    _ => {
                        let found = self.describe(expected);
                        self.error(
                            range,
                            format!("expected an array or slice, found `{found}`"),
                        );
                        (Ty::ERROR, Ty::ERROR)
                    }
                };
                for &p in self.body.lists[*prefix]
                    .iter()
                    .chain(self.body.lists[*suffix].iter())
                {
                    self.check_pat_in(p, elem, mode, uninit);
                }
                if let Some(slice) = slice {
                    self.check_pat_in(*slice, rest_ty, mode, uninit);
                }
            }
            Pat::Tuple { pats, rest } => {
                let elements = match self.shallow(expected).kind() {
                    TyKind::Tuple(elements) => {
                        let fits = match rest {
                            Some(_) => pats.len() <= elements.len(),
                            None => pats.len() == elements.len(),
                        };
                        if !fits {
                            let (want, got) = (elements.len(), pats.len());
                            self.error(
                                range,
                                format!(
                                    "mismatched types: expected a tuple with {want} element{}, found one with {got} element{}",
                                    plural(want),
                                    plural(got)
                                ),
                            );
                        }
                        fits.then_some(elements)
                    }
                    TyKind::Error => None,
                    TyKind::Infer(var) if rest.is_none() && self.general_var(var) => {
                        let vars: Vec<Ty> = self.body.lists[*pats]
                            .iter()
                            .map(|&p| {
                                let range = self.source_map.pats.get(p).copied();
                                self.new_var(false, range.unwrap_or_default())
                            })
                            .collect();
                        let tuple = Ty::tuple(&vars);
                        self.unify(expected, tuple);
                        Some(tuple_elements(tuple))
                    }
                    TyKind::Infer(var) if self.general_var(var) => {
                        self.error(range, "type annotations needed");
                        None
                    }
                    _ => {
                        let found: Vec<&str> = self.body.lists[*pats].iter().map(|_| "_").collect();
                        let found = match found.len() {
                            1 => "(_,)".to_owned(),
                            _ => format!("({})", found.join(", ")),
                        };
                        let expected = self.describe(expected);
                        self.error(
                            range,
                            format!("mismatched types: expected `{expected}`, found `{found}`"),
                        );
                        None
                    }
                };
                self.check_tuple_pats(&self.body.lists[*pats], *rest, elements, mode, uninit);
            }
            Pat::TupleStruct {
                strukt,
                variant,
                pats,
                rest,
            } => {
                if !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(
                        range,
                        "cannot match non-exhaustive tuple struct outside its defining crate",
                    );
                }
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty.unwrap_or_else(|| {
                    self.instantiate_adt((*strukt, *variant), generics, false, range)
                });
                let of_error = self.shallow(expected) == Ty::ERROR;
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
                let mut fields = self.variant_fields_of(ty, *variant, range);
                // What matches a value whose type is an error has errors
                // for types, as in rustc.
                if of_error {
                    fields = Ty::list(&vec![Ty::ERROR; fields.len()]);
                }
                self.register_struct_bounds(ty, &[], range);
                let fits = match rest {
                    Some(_) => pats.len() <= fields.len(),
                    None => pats.len() == fields.len(),
                };
                if !fits {
                    let (want, got) = (fields.len(), pats.len());
                    // rustc points at the fields, not the whole pattern.
                    let range = self.body.lists[*pats]
                        .first()
                        .and_then(|&p| self.source_map.pats.get(p).copied())
                        .unwrap_or(range);
                    let what = if items.structs[*strukt].is_enum() {
                        "tuple variant"
                    } else {
                        "tuple struct"
                    };
                    self.error(
                        range,
                        format!(
                            "this pattern has {got} field{}, but the corresponding {what} has {want} field{}",
                            plural(got),
                            plural(want)
                        ),
                    );
                }
                self.check_tuple_pats(
                    &self.body.lists[*pats],
                    *rest,
                    fits.then_some(fields),
                    mode,
                    uninit,
                );
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                rest,
            } => {
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty.unwrap_or_else(|| {
                    self.instantiate_adt((*strukt, *variant), generics, false, range)
                });
                self.register_struct_bounds(ty, &[], range);
                let of_error = self.shallow(expected) == Ty::ERROR;
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
                let mut field_types = self.variant_fields_of(ty, *variant, range);
                if of_error {
                    field_types = Ty::list(&vec![Ty::ERROR; field_types.len()]);
                }
                let def = items.structs[*strukt].variant(*variant);
                let is_union = items.structs[*strukt].is_union;
                if is_union {
                    if *rest {
                        self.error(range, "`..` cannot be used in union patterns");
                    }
                    if self.body.lists[*fields].len() != 1 {
                        self.error(range, "union patterns should have exactly one field");
                    }
                }
                if !rest && items.externally_non_exhaustive_variant(*strukt, *variant, self.module)
                {
                    self.error(range, "`..` required with variant marked as non-exhaustive");
                }
                if !rest
                    && !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(range, "`..` required with struct marked as non-exhaustive");
                }
                let names = self.source_map.pat_fields.get(pat);
                let mut private = Vec::new();
                let mut mentioned = Vec::new();
                let mut unknown = false;
                for (i, &(name, field_pat)) in self.body.lists[*fields].iter().enumerate() {
                    let (name_range, field_range) = names
                        .and_then(|n| n.get(i))
                        .copied()
                        .unwrap_or((range, range));
                    let field_ty = match def.field(name) {
                        _ if mentioned.contains(&name) => {
                            self.error(
                                field_range,
                                format!("field `{name}` bound multiple times in the pattern"),
                            );
                            Ty::ERROR
                        }
                        Some((index, _)) => {
                            if is_union
                                && self.unsafe_depth == 0
                                && !matches!(self.body.pats[field_pat], Pat::Wild)
                            {
                                self.error(
                                    field_range,
                                    "access to union field is unsafe and requires unsafe function or block",
                                );
                            }
                            field_types.get(index).copied().unwrap_or(Ty::ERROR)
                        }
                        None => {
                            let message = format!(
                                "{} `{}` does not have a field named `{name}`",
                                def.what(),
                                def.path()
                            );
                            self.error(name_range, message);
                            unknown = true;
                            Ty::ERROR
                        }
                    };
                    if let Some((_, field)) = def.field(name)
                        && !items.is_visible(field.vis, self.module)
                        && !mentioned.contains(&name)
                    {
                        private.push((name, name_range));
                    }
                    mentioned.push(name);
                    self.check_pat_in(field_pat, field_ty, mode, uninit);
                }
                self.private_fields(def.name, &private);
                // rustc reports unknown fields instead of missing ones.
                if !is_union && !rest && !unknown {
                    let missing: Vec<Symbol> = def
                        .fields
                        .iter()
                        .map(|f| f.name)
                        .filter(|name| !mentioned.contains(name))
                        .collect();
                    if !missing.is_empty() {
                        // Unlike struct expressions, every field is listed.
                        let names: Vec<String> = missing.iter().map(|n| format!("`{n}`")).collect();
                        let message = format!(
                            "pattern does not mention field{} {}",
                            plural(names.len()),
                            names.join(", ")
                        );
                        self.error(range, message);
                    }
                }
            }
            Pat::Unit(strukt, variant) => {
                if !items.structs[*strukt].is_enum()
                    && items.externally_non_exhaustive(*strukt, self.module)
                {
                    self.error(
                        range,
                        "cannot match non-exhaustive unit struct outside its defining crate",
                    );
                }
                let generics = body.pat_generic_args.get(pat);
                let ty = constructor_ty.unwrap_or_else(|| {
                    self.instantiate_adt((*strukt, *variant), generics, false, range)
                });
                if !self.unify(ty, expected) {
                    self.mismatch(expected, ty, range);
                }
            }
            Pat::ProjectedVariant { .. } => unreachable!("pattern resolved before type checking"),
        }
    }

    pub(super) fn projected_variant_pattern(
        &mut self,
        owner: TypeRefId,
        name: Symbol,
        fields: VariantPatternFields,
        range: TextRange,
    ) -> (Pat, Ty) {
        let ty = self.resolve_path_type(owner, true, true);
        let ty = self.normalize(ty, range);
        let TyKind::Adt(adt, _) = ty.kind() else {
            if !ty.has_error() {
                self.error(range, format!("expected enum type, found `{ty}`"));
            }
            return (Pat::Missing, Ty::ERROR);
        };
        let strukt = adt.strukt;
        let Some(variant) = self.items.structs[strukt].variant_named(name) else {
            self.error(range, format!("no variant named `{name}` in `{ty}`"));
            return (Pat::Missing, Ty::ERROR);
        };
        self.check_projected_pattern_regions(ty, range);
        let def = self.items.structs[strukt].variant(variant);
        let pattern = match fields {
            VariantPatternFields::Tuple { pats, rest } if def.kind == StructKind::Tuple => {
                Pat::TupleStruct {
                    strukt,
                    variant,
                    pats,
                    rest,
                }
            }
            VariantPatternFields::Tuple { .. } => {
                self.error(
                    range,
                    format!("expected tuple variant, found {} `{name}`", def.what()),
                );
                Pat::Missing
            }
            VariantPatternFields::Record { fields, rest } => Pat::Record {
                strukt,
                variant,
                fields,
                rest,
            },
        };
        (pattern, ty)
    }

    pub(super) fn check_projected_pattern_regions(&mut self, ty: Ty, range: TextRange) {
        if crate::regions::slots(self.items, ty) != 0 {
            self.error(
                range,
                "lifetimes in projected variant patterns are not supported yet",
            );
        }
    }

    /// `expected` without the references a pattern sees through, and the
    /// binding mode that leaves: by reference, mutable only if every
    /// reference was.
    pub(super) fn peel_refs(
        &mut self,
        pat: PatId,
        mut expected: Ty,
        mut mode: BindingMode,
    ) -> (Ty, BindingMode) {
        let mut derefs = 0;
        while let TyKind::Ref(m, pointee) = self.shallow(expected).kind() {
            expected = pointee;
            derefs += 1;
            mode = match mode {
                BindingMode::Ref(Mutability::Not) => BindingMode::Ref(Mutability::Not),
                _ => BindingMode::Ref(m),
            };
        }
        if derefs > 0 {
            self.pat_derefs.insert(pat, derefs);
        }
        (expected, mode)
    }

    /// The fields of a tuple or tuple struct pattern against the types of
    /// `elements`, if they fit.
    pub(super) fn check_tuple_pats(
        &mut self,
        pats: &[PatId],
        rest: Option<u32>,
        elements: Option<&[Ty]>,
        mode: BindingMode,
        uninit: bool,
    ) {
        for (i, &pat) in pats.iter().enumerate() {
            let ty = match (elements, rest) {
                (Some(elements), Some(rest)) if i >= rest as usize => {
                    elements[elements.len() - (pats.len() - i)]
                }
                (Some(elements), _) => elements[i],
                (None, _) => Ty::ERROR,
            };
            self.check_pat_in(pat, ty, mode, uninit);
        }
    }
}
