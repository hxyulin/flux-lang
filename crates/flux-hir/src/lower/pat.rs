//! Pattern lowering inside bodies.

use super::*;

impl<'a> Ctx<'a> {
    /// A whole pattern: of a parameter, a `let`, a `match` arm or a
    /// `let` condition. Its bindings come into scope as they are made.
    pub(super) fn lower_top_pat(
        &mut self,
        pat: Option<ast::Pat<'_>>,
        parent: SyntaxNode<'_>,
        site: PatSite,
    ) -> PatId {
        let saved = std::mem::take(&mut self.pat_binds);
        let id = self.lower_pat(pat, parent, site);
        self.pat_binds = saved;
        id
    }

    pub(super) fn lower_pat(
        &mut self,
        pat: Option<ast::Pat<'_>>,
        parent: SyntaxNode<'_>,
        site: PatSite,
    ) -> PatId {
        let edition = self.syntax_edition(pat.map_or(parent, |pat| pat.syntax()));
        let id = self.lower_pat_inner(pat, parent, site);
        if self.source_map.pat_editions.get(id).is_none() {
            self.source_map.pat_editions.insert(id, edition);
        }
        id
    }

    pub(super) fn lower_pat_inner(
        &mut self,
        pat: Option<ast::Pat<'_>>,
        parent: SyntaxNode<'_>,
        site: PatSite,
    ) -> PatId {
        let Some(pat) = pat else {
            return self.alloc_pat(Pat::Missing, parent.text_range());
        };
        let range = pat.syntax().text_range();
        let hir = match pat {
            ast::Pat::IdentPat(ident) => {
                let sub = ident
                    .pat()
                    .map(|sub| self.lower_pat(Some(sub), pat.syntax(), site));
                match ident.name() {
                    Some(name) => self.lower_ident_pat(name, ident, sub, site),
                    None => Pat::Missing,
                }
            }
            ast::Pat::WildcardPat(_) => Pat::Wild,
            ast::Pat::ParenPat(paren) => return self.lower_pat(paren.pat(), pat.syntax(), site),
            ast::Pat::TuplePat(tuple) => {
                let (pats, rest) = self.lower_tuple_fields(tuple.fields(), site);
                Pat::Tuple { pats, rest }
            }
            ast::Pat::TupleStructPat(tuple) => {
                let target = self.resolve_pattern_variant(tuple.path(), false);
                if let Some((PatternVariant::Nominal(strukt, _), _)) = target.as_ref() {
                    self.check_constructor_privacy(*strukt, tuple.path(), range);
                }
                let (pats, rest) = self.lower_tuple_fields(tuple.fields(), site);
                let Some((target, path)) = target else {
                    return self.alloc_pat(Pat::Missing, range);
                };
                let (strukt, variant) = match target {
                    PatternVariant::Nominal(strukt, variant) => (strukt, variant),
                    PatternVariant::Projected(owner, name) => {
                        return self.alloc_pat(
                            Pat::ProjectedVariant {
                                owner,
                                name,
                                fields: VariantPatternFields::Tuple { pats, rest },
                            },
                            range,
                        );
                    }
                };
                if self
                    .items
                    .externally_non_exhaustive_variant(strukt, variant, self.module)
                {
                    self.error(
                        range,
                        format!(
                            "variant `{}` is private",
                            self.items.structs[strukt].variant(variant).name
                        ),
                    );
                }
                let v = self.items.structs[strukt].variant(variant);
                if v.kind != StructKind::Tuple {
                    let message = match v.kind {
                        StructKind::Unit if v.enum_name.is_some() => format!(
                            "expected tuple struct or tuple variant, found unit variant `{path}`"
                        ),
                        StructKind::Unit => format!(
                            "expected tuple struct or tuple variant, found unit struct `{path}`"
                        ),
                        _ if v.enum_name.is_some() => format!(
                            "expected tuple struct or tuple variant, found struct variant `{path}`"
                        ),
                        _ => format!(
                            "cannot find tuple struct or tuple variant `{}` in this scope",
                            v.name
                        ),
                    };
                    self.error(range, message);
                    Pat::Missing
                } else {
                    let id = self.alloc_pat(
                        Pat::TupleStruct {
                            strukt,
                            variant,
                            pats,
                            rest,
                        },
                        range,
                    );
                    self.pat_generics(id, &path, tuple.path(), range);
                    return id;
                }
            }
            ast::Pat::RecordPat(record) => return self.lower_record_pat(record, site),
            ast::Pat::PathPat(path_pat) => {
                if self.names_value(path_pat.path()) {
                    return self.lower_const_pat(path_pat.path(), range);
                }
                let target = self.resolve_struct(path_pat.path(), range, false);
                match target {
                    Some((strukt, variant, path))
                        if self.items.structs[strukt].variant(variant).kind == StructKind::Unit =>
                    {
                        if self.items.externally_non_exhaustive_variant(
                            strukt,
                            variant,
                            self.module,
                        ) {
                            self.error(
                                range,
                                format!(
                                    "variant `{}` is private",
                                    self.items.structs[strukt].variant(variant).name
                                ),
                            );
                        }
                        let id = self.alloc_pat(Pat::Unit(strukt, variant), range);
                        self.pat_generics(id, &path, path_pat.path(), range);
                        return id;
                    }
                    Some((strukt, variant, path)) => {
                        let v = self.items.structs[strukt].variant(variant);
                        let what = match (v.kind, v.enum_name.is_some()) {
                            (StructKind::Tuple, false) => "tuple struct",
                            (StructKind::Tuple, true) => "tuple variant",
                            (_, false) => "struct",
                            (_, true) => "struct variant",
                        };
                        let message = format!(
                            "expected unit struct, unit variant or constant, found {what} `{path}`"
                        );
                        self.error(range, message);
                        Pat::Missing
                    }
                    None => Pat::Missing,
                }
            }
            ast::Pat::LiteralPat(literal) => match self.lower_literal_pat(literal) {
                Some(expr) => Pat::Expr(expr),
                None => Pat::Missing,
            },
            ast::Pat::RangePat(range_pat) => self.lower_range_pat(range_pat),
            ast::Pat::OrPat(or) => self.lower_or_pat(or, site),
            ast::Pat::BoxPat(_) => {
                self.error(range, "box patterns have been removed");
                Pat::Missing
            }
            ast::Pat::RefPat(r) => {
                let inner = self.lower_pat(r.pat(), pat.syntax(), site);
                Pat::Ref {
                    pat: inner,
                    mutable: r.mut_token().is_some(),
                }
            }
            ast::Pat::RestPat(_) => {
                self.error(range, "`..` patterns are not allowed here");
                Pat::Missing
            }
            ast::Pat::MacroPat(m) => {
                let Some(ExpandedBody { parse, file, .. }) = self.expand(m.syntax(), Fragment::Pat)
                else {
                    return self.alloc_pat(Pat::Missing, range);
                };
                let root = parse.tree().root();
                let inner = root.children().find_map(ast::Pat::cast);
                let expansion = self.enter_expansion(m.syntax(), file);
                let id = self.lower_pat(inner, root, site);
                self.leave_expansion(expansion);
                return id;
            }
            ast::Pat::SlicePat(slice) => self.lower_slice_pat(slice, site),
        };
        let id = self.alloc_pat(hir, range);
        if let Some(by_ref) = self.alt_mode.take() {
            self.alt_by_ref.insert(id, by_ref);
        }
        id
    }

    /// Records the generic arguments of a struct or variant pattern's
    /// path.
    pub(super) fn pat_generics(
        &mut self,
        id: PatId,
        path: &Path,
        node: Option<ast::Path<'_>>,
        range: TextRange,
    ) {
        if path.args.iter().all(Option::is_none) {
            return;
        }
        let range = node.map_or(range, |p| p.syntax().text_range());
        let strukt = match self.pats[id] {
            Pat::TupleStruct { strukt, .. } | Pat::Record { strukt, .. } | Pat::Unit(strukt, _) => {
                strukt
            }
            _ => return,
        };
        let is_enum = self.items.structs[strukt].is_enum();
        if let Some(generics) = self.variant_generics(path, range, is_enum) {
            self.pat_args.insert(id, generics);
        }
    }

    /// Whether `path`, in a pattern, names a constant, or something else
    /// in the value namespace that is not a struct or variant: what
    /// [`Self::lower_const_pat`] lowers.
    pub(super) fn names_value(&self, path: Option<ast::Path<'_>>) -> bool {
        let Some(path) = path.and_then(|p| lower_generic_path(p, &mut Vec::new())) else {
            return false;
        };
        if path.qself.is_some() {
            return true;
        }
        let Some(&first) = path.segments.first() else {
            return false;
        };
        if path.anchor == PathAnchor::Plain && path.segments.len() > 1 {
            // Known variants of a concrete impl Self lower as structural
            // variant patterns, including units. Associated constants and
            // abstract trait Self continue through constant-pattern lowering.
            if first == kw::SelfUpper
                && path.segments.len() == 2
                && self.self_target.is_some_and(|target| {
                    matches!(
                        self.items
                            .resolve_assoc(self.module, target, &path, 1, Ns::Types),
                        Ok(Resolved::Def(Def::Variant(..)))
                    )
                })
            {
                return false;
            }
            // `T::N`, and `Self::N` in a trait.
            if self.is_generic_param(first) || (first == kw::SelfUpper && self.self_is_any) {
                return true;
            }
            if first == kw::SelfUpper {
                let variant = self
                    .self_struct()
                    .and_then(|e| self.items.structs[e].variant_named(path.segments[1]));
                return variant.is_none()
                    && self.self_target.is_some_and(|target| {
                        matches!(
                            self.items
                                .resolve_assoc(self.module, target, &path, 1, Ns::Values),
                            Ok(Resolved::AssocConst(_) | Resolved::Assoc(_))
                        )
                    });
            }
        }
        matches!(
            self.items.resolve(self.module, &path, Ns::Values),
            Ok(
                Resolved::Def(Def::Const(_) | Def::Static(_) | Def::Function(_))
                    | Resolved::AssocConst(_)
                    | Resolved::Assoc(_)
                    | Resolved::TraitItem(..)
                    | Resolved::TypeRelative(_)
            )
        )
    }

    /// A path pattern naming a constant, `N`, `i32::MAX` or `T::N`, which
    /// matches only the constant's value.
    pub(super) fn lower_const_pat(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
    ) -> PatId {
        let expr = self.lower_value_path(path, range, None);
        let hir = match self.exprs[expr] {
            Expr::Path(Res::Function(f)) => {
                let what = if self.items.functions[f].owner.is_some() {
                    "associated function"
                } else {
                    "function"
                };
                let path = path.map_or(String::new(), |p| p.syntax().text().to_string());
                self.error(
                    range,
                    format!(
                        "expected unit struct, unit variant or constant, found {what} `{path}`"
                    ),
                );
                Pat::Missing
            }
            Expr::Path(Res::Static(_)) => {
                let path = path.map_or(String::new(), |p| p.syntax().text().to_string());
                self.error(
                    range,
                    format!(
                        "expected unit struct, unit variant or constant, found static `{path}`"
                    ),
                );
                Pat::Missing
            }
            Expr::Path(Res::ConstParam(_)) => {
                self.error(
                    range,
                    "constant parameters cannot be referenced in patterns",
                );
                Pat::Missing
            }
            Expr::Path(Res::Err) => Pat::Missing,
            _ => Pat::Expr(expr),
        };
        self.alloc_pat(hir, range)
    }

    /// `1`, `-1` or `true`, as an expression; other literals are
    /// reported.
    pub(super) fn lower_literal_pat(&mut self, pat: ast::LiteralPat<'_>) -> Option<ExprId> {
        let range = pat.syntax().text_range();
        let literal = pat.literal()?;
        let lit_range = literal.syntax().text_range();
        let hir = self.lower_literal(literal);
        if hir == Expr::Missing {
            return None;
        }
        let expr = self.alloc_expr(hir, lit_range);
        if let Some(file) = self.syntax_file(literal.syntax()) {
            self.source_map
                .lint_nodes
                .push((expr, file, literal.syntax().id()));
        }
        if pat.minus_token().is_none() {
            return Some(expr);
        }
        Some(self.alloc_expr(
            Expr::Unary {
                op: ast::UnaryOp::Neg,
                operand: expr,
            },
            range,
        ))
    }

    /// `a..=b`, `a..b`, `a..` or `..=b`, whose ends are literals or
    /// paths to constants.
    pub(super) fn lower_range_pat(&mut self, pat: ast::RangePat<'_>) -> Pat {
        let range = pat.syntax().text_range();
        let Some(op) = pat.op() else {
            return Pat::Missing;
        };
        // `a...b` is `a..=b`, which edition 2021 made an error.
        if op.kind() == flux_syntax::T![...]
            && pat.end().is_some()
            && !matches!(
                op.edition(),
                flux_syntax::Edition::E2015 | flux_syntax::Edition::E2018
            )
        {
            self.error(range, "`...` range patterns are deprecated");
            return Pat::Missing;
        }
        let inclusive = pat.op_kind() == Some(ast::RangeOp::Inclusive);
        let end = |this: &mut Self, end: Option<ast::Pat<'_>>| -> Result<Option<ExprId>, ()> {
            match end {
                None => Ok(None),
                Some(ast::Pat::LiteralPat(literal)) => {
                    this.lower_literal_pat(literal).map(Some).ok_or(())
                }
                Some(ast::Pat::PathPat(path)) => {
                    let at = path.syntax().text_range();
                    let ctxt = path.syntax().ctxt();
                    let local = path
                        .path()
                        .and_then(|p| lower_generic_path(p, &mut Vec::new()))
                        .and_then(|p| p.as_name())
                        .is_some_and(|name| this.lookup_local(name, ctxt).is_some());
                    if local {
                        this.error(at, "runtime values cannot be referenced in patterns");
                        return Err(());
                    }
                    let expr = this.lower_value_path(path.path(), at, None);
                    match this.exprs[expr] {
                        Expr::Path(Res::Err) => Err(()),
                        // Not a number: rustc says so of the range.
                        Expr::Path(Res::Function(_)) => {
                            this.error(
                                at,
                                "only `char` and numeric types are allowed in range patterns",
                            );
                            Err(())
                        }
                        _ => Ok(Some(expr)),
                    }
                }
                Some(other) => {
                    this.unsupported(other.syntax().text_range(), "this range pattern end");
                    Err(())
                }
            }
        };
        let (Ok(start), Ok(end_expr)) = (end(self, pat.start()), end(self, pat.end())) else {
            return Pat::Missing;
        };
        if inclusive && end_expr.is_none() {
            self.error(range, "inclusive range with no end");
            return Pat::Missing;
        }
        Pat::Range {
            start,
            end: end_expr,
            inclusive,
        }
    }

    /// `a | b`: the first alternative's bindings, which the others must
    /// bind too, and do with the same bindings.
    pub(super) fn lower_or_pat(&mut self, or: ast::OrPat<'_>, site: PatSite) -> Pat {
        let base = self.pat_binds.len();
        let mut first: Option<(Vec<(Ident, BindingId)>, TextRange)> = None;
        let start = self.pat_scratch.len();
        for alt in or.pats() {
            let alt_range = alt.syntax().text_range();
            self.or_reuse
                .push(first.as_ref().map(|(b, _)| b.clone()).unwrap_or_default());
            let id = self.lower_pat(Some(alt), or.syntax(), site);
            self.or_reuse.pop();
            let mine = self.pat_binds.split_off(base);
            match &first {
                None => first = Some((mine, alt_range)),
                Some((bound, first_range)) => {
                    for &(name, _) in bound {
                        if !mine.iter().any(|&(n, _)| n == name) {
                            self.error(
                                alt_range,
                                format!("variable `{name}` is not bound in all patterns"),
                            );
                        }
                    }
                    for &(name, _) in &mine {
                        if !bound.iter().any(|&(n, _)| n == name) {
                            self.error(
                                *first_range,
                                format!("variable `{name}` is not bound in all patterns"),
                            );
                        }
                    }
                }
            }
            self.pat_scratch.push(id);
        }
        if let Some((bound, _)) = first {
            self.pat_binds.extend(bound);
        }
        Pat::Or(self.lists.alloc(self.pat_scratch.drain(start..)))
    }

    /// `x`, `mut x`, `ref x`, `x @ pat`, or a unit struct's or unit
    /// variant's name, which is a pattern matching it rather than a new
    /// binding.
    pub(super) fn lower_ident_pat(
        &mut self,
        name: ast::Name<'_>,
        ident: ast::IdentPat<'_>,
        sub: Option<PatId>,
        site: PatSite,
    ) -> Pat {
        let range = name.syntax().text_range();
        let ctxt = name.syntax().ctxt();
        let name = Symbol::intern(name.text());
        let plain = ident.mut_token().is_none() && ident.ref_token().is_none() && sub.is_none();
        // A local of the name hides the items, as rustc's ribs do: the
        // pattern binds anew.
        let local = self.lookup_local(name, ctxt).is_some();
        if !local && self.is_const_param(name) {
            if plain {
                self.error(
                    range,
                    "constant parameters cannot be referenced in patterns",
                );
            } else {
                let site = site.describe();
                self.error(range, format!("{site} cannot shadow const parameters"));
            }
            return Pat::Missing;
        }
        let item = if local {
            None
        } else {
            self.items.lookup(self.module, name, Ns::Values)
        };
        let shadowed = match item {
            Some(Resolved::Def(Def::Struct(id))) => Some((id, 0)),
            Some(Resolved::Def(Def::Variant(id, v))) => Some((id, v)),
            // A constant's name is a pattern matching only its value.
            Some(Resolved::Def(Def::Const(c))) if plain => {
                let expr = self.alloc_expr(Expr::Path(Res::Const(c)), range);
                return Pat::Expr(expr);
            }
            Some(Resolved::Def(Def::Const(_))) => {
                let site = site.describe();
                self.error(range, format!("{site} cannot shadow constants"));
                None
            }
            Some(Resolved::Def(Def::Static(_))) => {
                let site = site.describe();
                self.error(range, format!("{site} cannot shadow statics"));
                None
            }
            _ => None,
        };
        if let Some((id, variant)) = shadowed {
            let v = self.items.structs[id].variant(variant);
            if v.kind == StructKind::Unit && plain {
                return Pat::Unit(id, variant);
            }
            let site = site.describe();
            let what = match (v.kind, v.enum_name.is_some()) {
                (StructKind::Unit, false) => "unit structs",
                (StructKind::Unit, true) => "unit variants",
                (_, false) => "tuple structs",
                (_, true) => "tuple variants",
            };
            self.error(range, format!("{site} cannot shadow {what}"));
        }
        let ident_name = Ident::new(name, ctxt);
        // A later alternative of an or-pattern binds the first's.
        let reused = self
            .or_reuse
            .iter()
            .rev()
            .find_map(|names| names.iter().find(|&&(n, _)| n == ident_name))
            .map(|&(_, b)| b);
        // `ref mut x`'s `mut` follows `ref`; one before it, `mut ref x`,
        // makes the binding mutable, which is unstable.
        let ref_start = ident.ref_token().map(|t| t.raw_range().start());
        let ref_mut = ref_start.is_some_and(|start| {
            ident
                .syntax()
                .children_with_tokens()
                .any(|t| t.kind() == flux_syntax::T![mut] && t.raw_range().start() > start)
        });
        if ident
            .mut_token()
            .zip(ref_start)
            .is_some_and(|(m, start)| m.raw_range().start() < start)
        {
            self.error(range, "mutable by-reference bindings are experimental");
        }
        let by_ref = ref_start.map(|_| ref_mut);
        if self.pat_binds.iter().any(|&(n, _)| n == ident_name) {
            self.error(
                range,
                format!("identifier `{name}` is bound more than once in the same pattern"),
            );
        }
        let binding = match reused {
            Some(binding) => {
                let first = &self.bindings[binding];
                let mutable = ident.mut_token().is_some() && by_ref.is_none();
                if first.by_ref != by_ref {
                    self.alt_mode = Some(by_ref);
                }
                if first.by_ref != by_ref || first.mutable != mutable {
                    self.error(
                        range,
                        format!(
                            "variable `{name}` is bound inconsistently across alternatives separated by `|`"
                        ),
                    );
                }
                binding
            }
            None => {
                let binding = self.bindings.alloc(Binding {
                    name,
                    mutable: ident.mut_token().is_some() && by_ref.is_none(),
                    by_ref,
                });
                self.scopes.push((ident_name, binding));
                binding
            }
        };
        self.pat_binds.push((ident_name, binding));
        Pat::Bind { binding, sub }
    }

    /// `[a, .., z]`, `[x, rest @ ..]`: the patterns before and after the
    /// `..` (one at most), and what it is.
    pub(super) fn lower_slice_pat(&mut self, slice: ast::SlicePat<'_>, site: PatSite) -> Pat {
        let start = self.pat_scratch.len();
        let mut split = None;
        let mut middle: Option<PatId> = None;
        for field in slice.pats() {
            let range = field.syntax().text_range();
            let rest = match field {
                ast::Pat::RestPat(_) => Some(self.alloc_pat(Pat::Wild, range)),
                // `rest @ ..` binds whatever the name, as rustc's does.
                ast::Pat::IdentPat(ident) if matches!(ident.pat(), Some(ast::Pat::RestPat(_))) => {
                    let dots = ident.pat().map_or(range, |p| p.syntax().text_range());
                    let wild = self.alloc_pat(Pat::Wild, dots);
                    let bound = match ident.name() {
                        Some(name) => self.lower_ident_pat(name, ident, Some(wild), site),
                        None => Pat::Missing,
                    };
                    let id = self.alloc_pat(bound, range);
                    if let Some(by_ref) = self.alt_mode.take() {
                        self.alt_by_ref.insert(id, by_ref);
                    }
                    Some(id)
                }
                _ => None,
            };
            match rest {
                Some(_) if middle.is_some() => {
                    self.error(range, "`..` can only be used once per slice pattern");
                }
                Some(rest) => {
                    middle = Some(rest);
                    split = Some(self.pat_scratch.len());
                }
                None => {
                    let parent = field.syntax();
                    let lowered = self.lower_pat(Some(field), parent, site);
                    self.pat_scratch.push(lowered);
                }
            }
        }
        let suffix = self.lists.alloc(
            self.pat_scratch
                .drain(split.unwrap_or(self.pat_scratch.len())..),
        );
        let prefix = self.lists.alloc(self.pat_scratch.drain(start..));
        Pat::Slice {
            prefix,
            slice: middle,
            suffix,
        }
    }

    /// The fields of a tuple or tuple struct pattern, and where `..` is.
    pub(super) fn lower_tuple_fields(
        &mut self,
        fields: ast::AstChildren<'_, ast::Pat<'_>>,
        site: PatSite,
    ) -> (SliceId<PatId>, Option<u32>) {
        let start = self.pat_scratch.len();
        let mut rest = None;
        for field in fields {
            if let ast::Pat::RestPat(dots) = field {
                if rest.is_some() {
                    self.error(
                        dots.syntax().text_range(),
                        "`..` can only be used once per tuple pattern",
                    );
                }
                rest.get_or_insert((self.pat_scratch.len() - start) as u32);
                continue;
            }
            let parent = field.syntax();
            let pat = self.lower_pat(Some(field), parent, site);
            self.pat_scratch.push(pat);
        }
        (self.lists.alloc(self.pat_scratch.drain(start..)), rest)
    }

    /// `S { a, b: x, .. }` or `E::V { a, .. }`
    pub(super) fn lower_record_pat(&mut self, record: ast::RecordPat<'_>, site: PatSite) -> PatId {
        let range = record.syntax().text_range();
        let target = self.resolve_pattern_variant(record.path(), true);
        let fields_start = self.pat_field_scratch.len();
        let ranges_start = self.pat_field_range_scratch.len();
        let mut rest = false;
        if let Some(list) = record.record_pat_field_list() {
            rest = list.rest_pat().is_some();
            for field in list.fields() {
                if !crate::item_tree::item_enabled(field.syntax(), &mut self.diagnostics) {
                    continue;
                }
                check_attrs(field.attrs(), &mut self.diagnostics);
                let (name, name_range) = match (field.name_ref(), field.pat()) {
                    (Some(name), _) => (name.text(), name.syntax().text_range()),
                    // `S { a }` and `S { mut a }` bind the field `a`.
                    (None, Some(ast::Pat::IdentPat(ident))) => match ident.name() {
                        Some(name) => (name.text(), name.syntax().text_range()),
                        None => continue,
                    },
                    _ => continue,
                };
                let pat = self.lower_pat(field.pat(), field.syntax(), site);
                self.pat_field_scratch.push((Symbol::intern(name), pat));
                self.pat_field_range_scratch
                    .push((name_range, field.syntax().text_range()));
            }
        }
        let Some((target, path)) = target else {
            self.pat_field_scratch.truncate(fields_start);
            self.pat_field_range_scratch.truncate(ranges_start);
            return self.alloc_pat(Pat::Missing, range);
        };
        if matches!(target, PatternVariant::Nominal(strukt, _) if self.items.structs[strukt].is_union)
        {
            self.pat_field_scratch.truncate(fields_start);
            self.pat_field_range_scratch.truncate(ranges_start);
            self.error(range, "union patterns are not supported yet");
            return self.alloc_pat(Pat::Missing, range);
        }
        let fields = self
            .lists
            .alloc(self.pat_field_scratch.drain(fields_start..));
        let pattern = match target {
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
        let id = self.alloc_pat(pattern, range);
        self.source_map
            .pat_fields
            .insert(id, self.pat_field_range_scratch.drain(ranges_start..));
        self.pat_generics(id, &path, record.path(), range);
        id
    }
}
