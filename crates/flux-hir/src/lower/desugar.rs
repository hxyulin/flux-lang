//! Desugaring of destructuring assignments, ranges, `for` loops, `async`, and C-variadics.

use super::*;

impl<'a> Ctx<'a> {
    /// Evaluate and destructure the complete RHS before evaluating assignees.
    /// Tuple and array annotations fix the value's shape before pattern binding.
    pub(super) fn lower_destructuring_assignment(
        &mut self,
        lhs: ast::Expr<'_>,
        rhs: Option<ast::Expr<'_>>,
        range: TextRange,
    ) -> ExprId {
        fn bind_place(
            ctx: &mut Ctx<'_>,
            lhs: ExprId,
            range: TextRange,
            assignments: &mut Vec<Stmt>,
        ) -> PatId {
            let binding = ctx.bindings.alloc(Binding {
                name: Symbol::intern("__assignment_value"),
                mutable: false,
                by_ref: None,
            });
            let rhs = ctx.alloc_expr(Expr::Path(Res::Local(binding)), range);
            let expr = ctx.alloc_expr(
                Expr::Binary {
                    op: BinaryOp::Assign(None),
                    lhs,
                    rhs,
                },
                range,
            );
            assignments.push(Stmt::Expr {
                expr,
                has_semicolon: true,
            });
            ctx.alloc_pat(Pat::Bind { binding, sub: None }, range)
        }

        fn pattern(
            ctx: &mut Ctx<'_>,
            expr: ast::Expr<'_>,
            assignments: &mut Vec<Stmt>,
        ) -> (PatId, TypeRef) {
            let range = expr.syntax().text_range();
            let (pat, ty) = match expr {
                ast::Expr::TupleExpr(tuple) => {
                    let (pats, types): (Vec<_>, Vec<_>) = tuple
                        .fields()
                        .map(|field| pattern(ctx, field, assignments))
                        .unzip();
                    let pats = ctx.lists.alloc(pats);
                    (
                        ctx.alloc_pat(Pat::Tuple { pats, rest: None }, range),
                        TypeRef::Tuple(types.into()),
                    )
                }
                ast::Expr::ArrayExpr(array) if array.semicolon_token().is_none() => {
                    let mut fields = Vec::new();
                    let mut rest = None;
                    for element in array.exprs() {
                        if let ast::Expr::RangeExpr(dots) = element
                            && dots.op_kind() == Some(ast::RangeOp::Exclusive)
                            && dots.start().is_none()
                            && dots.end().is_none()
                        {
                            let at = element.syntax().text_range();
                            if rest.is_some() {
                                ctx.error(at, "`..` can only be used once per array assignment");
                            } else {
                                rest = Some((fields.len(), ctx.alloc_pat(Pat::Wild, at)));
                            }
                        } else {
                            fields.push(pattern(ctx, element, assignments).0);
                        }
                    }
                    let ty = match rest {
                        Some(_) => TypeRef::Infer,
                        None => TypeRef::Array {
                            elem: Box::new(TypeRef::Infer),
                            len: Box::new(crate::ArrayLen {
                                kind: crate::ArrayLenKind::Lit {
                                    value: fields.len() as u128,
                                    suffix: None,
                                },
                                range,
                            }),
                        },
                    };
                    let split = rest.map_or(fields.len(), |(split, _)| split);
                    let suffix = ctx.lists.alloc(fields.drain(split..));
                    let prefix = ctx.lists.alloc(fields);
                    (
                        ctx.alloc_pat(
                            Pat::Slice {
                                prefix,
                                slice: rest.map(|(_, pat)| pat),
                                suffix,
                            },
                            range,
                        ),
                        ty,
                    )
                }
                ast::Expr::ArrayExpr(_) => {
                    ctx.error(range, "invalid left-hand side of assignment");
                    (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer)
                }
                ast::Expr::CallExpr(call) => {
                    let path = match call.expr() {
                        Some(ast::Expr::PathExpr(path)) => path.path(),
                        _ => None,
                    };
                    let target = path.and_then(|path| ctx.resolve_struct(Some(path), range, false));
                    let Some((strukt, variant, written)) = target else {
                        ctx.error(range, "invalid left-hand side of assignment");
                        return (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer);
                    };
                    let data = ctx.items.structs[strukt].variant(variant);
                    if data.kind != StructKind::Tuple
                        || ctx
                            .items
                            .externally_non_exhaustive_variant(strukt, variant, ctx.module)
                    {
                        ctx.error(range, "expected tuple struct or tuple variant");
                        return (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer);
                    }
                    ctx.check_constructor_privacy(strukt, path, range);
                    let mut fields = Vec::new();
                    let mut rest = None;
                    for field in call.arg_list().into_iter().flat_map(|args| args.args()) {
                        if matches!(&field, ast::Expr::RangeExpr(dots)
                            if dots.op_kind() == Some(ast::RangeOp::Exclusive)
                                && dots.start().is_none() && dots.end().is_none())
                        {
                            if rest.replace(fields.len() as u32).is_some() {
                                ctx.error(
                                    field.syntax().text_range(),
                                    "`..` can only be used once per tuple struct assignment",
                                );
                            }
                        } else {
                            fields.push(pattern(ctx, field, assignments).0);
                        }
                    }
                    let pats = ctx.lists.alloc(fields);
                    let pat = ctx.alloc_pat(
                        Pat::TupleStruct {
                            strukt,
                            variant,
                            pats,
                            rest,
                        },
                        range,
                    );
                    ctx.pat_generics(pat, &written, path, range);
                    (pat, TypeRef::Infer)
                }
                ast::Expr::RecordExpr(record) => {
                    let Some((target, path)) = ctx.resolve_pattern_variant(record.path(), true)
                    else {
                        return (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer);
                    };
                    if matches!(target, PatternVariant::Nominal(strukt, _) if ctx.items.structs[strukt].is_union)
                    {
                        ctx.error(range, "union patterns are not supported yet");
                        return (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer);
                    }
                    let mut fields = Vec::new();
                    let mut ranges = Vec::new();
                    let mut rest = false;
                    if let Some(list) = record.record_expr_field_list() {
                        rest = list.dot2_token().is_some();
                        if let Some(base) = list.spread() {
                            ctx.error(
                                base.syntax().text_range(),
                                "invalid left-hand side of assignment",
                            );
                        }
                        for field in list.fields() {
                            if !crate::item_tree::item_enabled(field.syntax(), &mut ctx.diagnostics)
                            {
                                continue;
                            }
                            check_attrs(field.attrs(), &mut ctx.diagnostics);
                            let Some(name) = field.name_ref() else {
                                continue;
                            };
                            let symbol = Symbol::intern(name.text());
                            let at = name.syntax().text_range();
                            let pat = if let Some(expr) = field.expr() {
                                pattern(ctx, expr, assignments).0
                            } else {
                                ctx.path_ctxt = name.syntax().ctxt();
                                let res = ctx.resolve_name(symbol, at);
                                let lhs = ctx.alloc_expr(Expr::Path(res), at);
                                let pat = bind_place(ctx, lhs, at, assignments);
                                ctx.source_map.assignment_patterns.insert(pat, ());
                                pat
                            };
                            fields.push((symbol, pat));
                            ranges.push((at, field.syntax().text_range()));
                        }
                    }
                    let fields = ctx.lists.alloc(fields);
                    let pat = match target {
                        PatternVariant::Nominal(strukt, variant) => Pat::Record {
                            strukt,
                            variant,
                            fields,
                            rest,
                        },
                        PatternVariant::Projected(owner, name) => Pat::ProjectedVariant {
                            owner,
                            name,
                            fields: VariantPatternFields::Record { fields, rest },
                        },
                    };
                    let pat = ctx.alloc_pat(pat, range);
                    ctx.source_map.pat_fields.insert(pat, ranges);
                    ctx.pat_generics(pat, &path, record.path(), range);
                    (pat, TypeRef::Infer)
                }
                ast::Expr::UnderscoreExpr(_) => (ctx.alloc_pat(Pat::Wild, range), TypeRef::Infer),
                ast::Expr::RangeExpr(_) => {
                    ctx.unsupported(range, "rest patterns in destructuring assignments");
                    (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer)
                }
                ast::Expr::ParenExpr(paren) => match paren.expr() {
                    Some(expr) => pattern(ctx, expr, assignments),
                    None => (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer),
                },
                ast::Expr::PathExpr(path_expr) if ctx.is_unit_ctor_path(path_expr.path()) => {
                    match ctx.resolve_struct(path_expr.path(), range, false) {
                        Some((strukt, variant, written))
                            if ctx.items.structs[strukt].variant(variant).kind
                                == StructKind::Unit =>
                        {
                            if ctx
                                .items
                                .externally_non_exhaustive_variant(strukt, variant, ctx.module)
                            {
                                ctx.error(
                                    range,
                                    format!(
                                        "variant `{}` is private",
                                        ctx.items.structs[strukt].variant(variant).name
                                    ),
                                );
                            }
                            let pat = ctx.alloc_pat(Pat::Unit(strukt, variant), range);
                            ctx.pat_generics(pat, &written, path_expr.path(), range);
                            (pat, TypeRef::Infer)
                        }
                        _ => (ctx.alloc_pat(Pat::Missing, range), TypeRef::Infer),
                    }
                }
                place => {
                    let lhs = ctx.lower_expr(place);
                    (bind_place(ctx, lhs, range, assignments), TypeRef::Infer)
                }
            };
            ctx.source_map.assignment_patterns.insert(pat, ());
            (pat, ty)
        }
        let rhs = self.lower_opt(rhs, lhs.syntax());
        let mut statements = Vec::new();
        let (pat, ty) = pattern(self, lhs, &mut statements);
        let ty = self.alloc_type(ty);
        statements.insert(
            0,
            Stmt::Let {
                pat,
                ty: Some(ty),
                init: Some(rhs),
                else_branch: None,
            },
        );
        let stmts = self.lists.alloc(statements);
        self.alloc_expr(
            Expr::Block {
                stmts,
                tail: None,
                is_unsafe: false,
            },
            range,
        )
    }

    /// Whether `path` in an assignment LHS names a unit struct or unit variant
    /// (not shadowed by a local binding), so it destructures as `Pat::Unit`.
    pub(super) fn is_unit_ctor_path(&self, path: Option<ast::Path<'_>>) -> bool {
        let Some(ast_path) = path else {
            return false;
        };
        let Some(lowered) = lower_generic_path(ast_path, &mut Vec::new()) else {
            return false;
        };
        if lowered.qself.is_some() {
            return false;
        }
        if let Some(name) = lowered.as_name()
            && self.lookup_local(name, ast_path.syntax().ctxt()).is_some()
        {
            return false;
        }
        let target = match self.items.resolve(self.module, &lowered, Ns::Values) {
            Ok(Resolved::Def(Def::Struct(id))) => Some((id, 0)),
            Ok(Resolved::Def(Def::Variant(id, v))) => Some((id, v)),
            Ok(Resolved::SelfType) => self.self_struct().map(|id| (id, 0)),
            _ => match self.items.resolve(self.module, &lowered, Ns::Types) {
                Ok(Resolved::Def(Def::Struct(id))) => Some((id, 0)),
                Ok(Resolved::Def(Def::Variant(id, v))) => Some((id, v)),
                Ok(Resolved::Def(Def::TypeAlias(a))) => match self.items.alias_target(a) {
                    Some(ImplTarget::Struct(id)) => Some((id, 0)),
                    _ => None,
                },
                _ => None,
            },
        };
        target.is_some_and(|(id, v)| {
            !self.items.structs[id].is_enum()
                && v == 0
                && self.items.structs[id].variant(0).kind == StructKind::Unit
                || self.items.structs[id].is_enum()
                    && self.items.structs[id].variant(v).kind == StructKind::Unit
        })
    }

    /// A range, as rustc lowers it: `a..b` is `Range { start: a, end: b }`,
    /// `a..=b` is `RangeInclusive::new(a, b)`, and so on, with `core`'s
    /// range structs.
    pub(super) fn lower_range(&mut self, r: ast::RangeExpr<'_>) -> ExprId {
        let syntax = r.syntax();
        let range = syntax.text_range();
        let start = r.start().map(|e| self.lower_expr(e));
        let end = r.end().map(|e| self.lower_expr(e));
        let inclusive = r.op_kind() == Some(ast::RangeOp::Inclusive);
        let lang = match (start, end, inclusive) {
            (None, None, false) => "RangeFull",
            (Some(_), None, false) => "RangeFrom",
            (None, Some(_), false) => "RangeTo",
            (Some(_), Some(_), false) => "Range",
            (Some(_), Some(_), true) => "RangeInclusive",
            (None, Some(_), true) => "RangeToInclusive",
            // The parser reported the missing end.
            (_, None, true) => return self.alloc_expr(Expr::Missing, range),
        };
        let Some(&strukt) = self.items.lang_enums.get(&Symbol::intern(lang)) else {
            return self.unsupported_expr_id(range, "ranges");
        };
        if let (Some(start), Some(end), true) = (start, end, inclusive) {
            let new = self
                .items
                .assoc_function(ImplTarget::Struct(strukt), Symbol::intern("new"));
            let Some(new) = new else {
                return self.unsupported_expr_id(range, "ranges");
            };
            let callee = self.alloc_expr(Expr::Path(Res::Function(new)), range);
            self.source_map.segments.insert(callee, range);
            return alloc_expr!(
                self,
                Expr::Call {
                    callee,
                    args: self.lists.alloc([start, end]),
                },
                range,
            );
        }
        let fields: Vec<(Symbol, ExprId)> = [("start", start), ("end", end)]
            .into_iter()
            .filter_map(|(name, e)| Some((Symbol::intern(name), e?)))
            .collect();
        if fields.is_empty() {
            self.alloc_expr(Expr::Path(Res::Struct(strukt)), range)
        } else {
            let ranges = std::iter::repeat_n(range, fields.len());
            let id = alloc_expr!(
                self,
                Expr::Record {
                    target: RecordTarget::Nominal(strukt, 0),
                    fields: self.lists.alloc(fields),
                    spread: None,
                },
                range,
            );
            self.source_map.expr_fields.insert(id, ranges);
            self.source_map.paths.insert(id, range);
            id
        }
    }

    pub(super) fn coroutine_call(&mut self, lang: &str, value: ExprId, range: TextRange) -> ExprId {
        let Some(&function) = self.items.lang_fns.get(&Symbol::intern(lang)) else {
            self.error(range, "missing coroutine runtime operation");
            return self.alloc_expr(Expr::Missing, range);
        };
        let callee = self.alloc_expr(Expr::Path(Res::Function(function)), range);
        let args = self.lists.alloc([value]);
        self.alloc_expr(Expr::Call { callee, args }, range)
    }

    pub(super) fn async_parameter_bindings(
        &mut self,
        params: &mut [PatId],
        range: TextRange,
    ) -> Vec<Stmt> {
        let mut statements = Vec::new();
        for (index, original) in params.iter_mut().enumerate() {
            let at = self
                .source_map
                .pats
                .get(*original)
                .copied()
                .unwrap_or(range);
            let name = Symbol::intern(&format!("__async_argument_{index}"));
            let raw = self.bindings.alloc(Binding {
                name,
                mutable: false,
                by_ref: None,
            });
            self.move_captures.insert(raw, ());
            let value = self.alloc_expr(Expr::Path(Res::Local(raw)), at);
            let held = self.bindings.alloc(Binding {
                name,
                mutable: false,
                by_ref: None,
            });
            let held_pat = self.alloc_pat(
                Pat::Bind {
                    binding: held,
                    sub: None,
                },
                at,
            );
            // A named whole-value move prevents precise capture from discarding
            // unused fields before the future is first polled.
            statements.push(Stmt::Let {
                pat: held_pat,
                ty: None,
                init: Some(value),
                else_branch: None,
            });
            let value = self.alloc_expr(Expr::Path(Res::Local(held)), at);
            statements.push(Stmt::Let {
                pat: *original,
                ty: None,
                init: Some(value),
                else_branch: None,
            });
            *original = self.alloc_pat(
                Pat::Bind {
                    binding: raw,
                    sub: None,
                },
                at,
            );
        }
        statements
    }

    pub(super) fn lower_async_function(
        &mut self,
        block: ast::BlockExpr<'_>,
        params: &mut [PatId],
    ) -> ExprId {
        let range = block.syntax().text_range();
        let statements = self.async_parameter_bindings(params, range);
        let saved_async = std::mem::replace(&mut self.in_async, true);
        let saved_kind = std::mem::replace(&mut self.body_kind, BodyKind::Closure);
        let body = self.lower_block_inner(block);
        self.in_async = saved_async;
        self.body_kind = saved_kind;
        self.async_future(statements, body, None, None, range)
    }

    pub(super) fn async_future(
        &mut self,
        statements: Vec<Stmt>,
        body: ExprId,
        ret: Option<TypeRefId>,
        closure_move: Option<bool>,
        range: TextRange,
    ) -> ExprId {
        let stmts = self.lists.alloc(statements);
        let body = self.alloc_expr(
            Expr::Block {
                stmts,
                tail: Some(body),
                is_unsafe: false,
            },
            range,
        );
        let params = self.lists.alloc([]);
        let param_types = self.lists.alloc([]);
        let closure = self.alloc_expr(
            Expr::Closure {
                params,
                param_types,
                ret,
                body,
                is_move: closure_move.unwrap_or(true),
                is_async: true,
            },
            range,
        );
        if let Some(is_move) = closure_move {
            self.async_closure_bodies.insert(closure, is_move);
        }
        self.coroutine_call("coroutine_new", closure, range)
    }

    pub(super) fn lower_variadic_function(
        &mut self,
        block: ast::BlockExpr<'_>,
        param: ast::Param<'_>,
    ) -> ExprId {
        let range = param.syntax().text_range();
        let Some(&start) = self.items.lang_fns.get(&Symbol::intern("va_start")) else {
            self.error(range, "missing `va_start` lang item");
            let checkpoint = self.scopes.len();
            let _ = self.lower_top_pat(param.pat(), param.syntax(), PatSite::Let);
            self.check_duplicate_params(0, checkpoint);
            return self.lower_block(block);
        };
        // The compiler-owned local ties the cursor to this invocation. Its
        // borrow prevents returning the cursor or otherwise letting it escape.
        let scope = self.bindings.alloc(Binding {
            name: Symbol::intern("__va_scope"),
            mutable: true,
            by_ref: None,
        });
        let scope_pat = self.alloc_pat(
            Pat::Bind {
                binding: scope,
                sub: None,
            },
            range,
        );
        let empty = self.lists.alloc([]);
        let scope_init = self.alloc_expr(Expr::Tuple(empty), range);
        let local = self.alloc_expr(Expr::Path(Res::Local(scope)), range);
        let lifetime = self.alloc_expr(
            Expr::Ref {
                mutable: true,
                expr: local,
            },
            range,
        );
        let callee = self.alloc_expr(Expr::Path(Res::Function(start)), range);
        let args = self.lists.alloc([lifetime]);
        let call = self.alloc_expr(Expr::Call { callee, args }, range);
        let stmts = self.lists.alloc([]);
        let init = self.alloc_expr(
            Expr::Block {
                stmts,
                tail: Some(call),
                is_unsafe: true,
            },
            range,
        );
        let checkpoint = self.scopes.len();
        let pat = self.lower_top_pat(param.pat(), param.syntax(), PatSite::Let);
        self.check_duplicate_params(0, checkpoint);
        let body = self.lower_block(block);
        let stmts = self.lists.alloc([
            Stmt::Let {
                pat: scope_pat,
                ty: None,
                init: Some(scope_init),
                else_branch: None,
            },
            Stmt::Let {
                pat,
                ty: None,
                init: Some(init),
                else_branch: None,
            },
        ]);
        self.alloc_expr(
            Expr::Block {
                stmts,
                tail: Some(body),
                is_unsafe: false,
            },
            range,
        )
    }

    /// `for pat in head { body }`, as rustc lowers it:
    ///
    /// ```text
    /// match IntoIterator::into_iter(head) {
    ///     mut iter => loop {
    ///         match Iterator::next(&mut iter) {
    ///             None => break,
    ///             Some(pat) => body,
    ///         }
    ///     },
    /// }
    /// ```
    ///
    /// where `iter` cannot be named. Every node it adds maps to the
    /// `for`, but the call of `into_iter`, which maps to `head`.
    pub(super) fn lower_for(&mut self, for_expr: ast::ForExpr<'_>) -> ExprId {
        let syntax = for_expr.syntax();
        let range = syntax.text_range();
        let head = self.lower_opt(for_expr.iterable(), syntax);
        let head_range = self.source_map.exprs.get(head).copied().unwrap_or(range);
        let label = self.loop_label(for_expr.label());
        let lang_fn = |this: &Self, lang: &str, name: &str| match this
            .items
            .lang_traits
            .get(&Symbol::intern(lang))
        {
            Some(&t) => Res::Assoc {
                ty: None,
                trait_: Some(t),
                name: Symbol::intern(name),
            },
            None => Res::Err,
        };
        let option = self
            .items
            .lang_enums
            .get(&Symbol::intern("Option"))
            .copied();
        let (Res::Assoc { .. }, Res::Assoc { .. }, Some(option)) = (
            lang_fn(self, "IntoIterator", "into_iter"),
            lang_fn(self, "iterator", "next"),
            option,
        ) else {
            return self.unsupported_expr_id(range, "`for` loops");
        };
        // `IntoIterator::into_iter(head)`
        let into_iter = lang_fn(self, "IntoIterator", "into_iter");
        let callee = self.alloc_expr(Expr::Path(into_iter), head_range);
        self.source_map.segments.insert(callee, head_range);
        let scrutinee = alloc_expr!(
            self,
            Expr::Call {
                callee,
                args: self.lists.alloc([head]),
            },
            head_range,
        );
        // `mut iter`
        let iter_name = Symbol::intern("iter");
        let iter = self.bindings.alloc(Binding {
            name: iter_name,
            mutable: true,
            by_ref: None,
        });
        let iter_pat = self.alloc_pat(
            Pat::Bind {
                binding: iter,
                sub: None,
            },
            range,
        );
        // `Iterator::next(&mut iter)`
        let loop_id = self.alloc_expr(Expr::Missing, range);
        let next = lang_fn(self, "iterator", "next");
        let next_callee = self.alloc_expr(Expr::Path(next), head_range);
        self.source_map.segments.insert(next_callee, head_range);
        let iter_ref = self.alloc_expr(Expr::Path(Res::Local(iter)), head_range);
        let iter_mut = self.alloc_expr(
            Expr::Ref {
                mutable: true,
                expr: iter_ref,
            },
            head_range,
        );
        let next_call = alloc_expr!(
            self,
            Expr::Call {
                callee: next_callee,
                args: self.lists.alloc([iter_mut]),
            },
            head_range,
        );
        // `None => break`
        let variant = |name: &str| {
            self.items.structs[option]
                .variants
                .as_ref()
                .and_then(|vs| vs.iter().position(|v| v.name.as_str() == name))
                .unwrap_or(0) as u32
        };
        let (none, some) = (variant("None"), variant("Some"));
        let none_pat = self.alloc_pat(Pat::Unit(option, none), range);
        let exit = self.alloc_expr(
            Expr::Break {
                value: None,
                target: Some(loop_id),
            },
            range,
        );
        // `Some(pat) => body`, the body seeing the pattern's bindings.
        let scope = self.scopes.len();
        let pat = self.lower_top_pat(for_expr.pat(), syntax, PatSite::Let);
        let pat_range = self.source_map.pats.get(pat).copied().unwrap_or(range);
        let some_pat = alloc_pat!(
            self,
            Pat::TupleStruct {
                strukt: option,
                variant: some,
                pats: self.lists.alloc([pat]),
                rest: None,
            },
            pat_range,
        );
        self.loops.push((label, loop_id, false));
        let body = self.lower_opt_block(for_expr.loop_body(), syntax);
        self.loops.pop();
        self.scopes.truncate(scope);
        let inner = alloc_expr!(
            self,
            Expr::Match {
                scrutinee: next_call,
                arms: self.lists.alloc([
                    MatchArm {
                        pat: none_pat,
                        guard: None,
                        body: exit,
                    },
                    MatchArm {
                        pat: some_pat,
                        guard: None,
                        body,
                    },
                ]),
            },
            range,
        );
        let loop_body = alloc_expr!(
            self,
            Expr::Block {
                stmts: self.lists.alloc([Stmt::Expr {
                    expr: inner,
                    has_semicolon: false,
                }]),
                tail: None,
                is_unsafe: false,
            },
            range,
        );
        self.exprs[loop_id] = Expr::Loop {
            body: loop_body,
            source: LoopSource::For,
        };
        alloc_expr!(
            self,
            Expr::Match {
                scrutinee,
                arms: self.lists.alloc([MatchArm {
                    pat: iter_pat,
                    guard: None,
                    body: loop_id,
                }]),
            },
            range,
        )
    }
}
