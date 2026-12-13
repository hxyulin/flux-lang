//! Struct, union, enum, constructor, and built-in derive collection.

use super::*;

impl Collector<'_> {
    /// Reads the attributes of a struct, union or enum, and reports those
    /// it cannot have.
    pub(super) fn adt_attrs(
        &mut self,
        ctx: Ctx,
        attrs: ast::AstChildren<'_, ast::Attr<'_>>,
        is_union: bool,
    ) -> AdtAttrs {
        let is_core = self.items.is_core(ctx.module);
        let mut out = AdtAttrs {
            derives: Vec::new(),
            non_exhaustive: false,
            lang: None,
            hints: Vec::new(),
            repr_align: 1,
            repr_pack: None,
        };
        for attr in crate::cfg::Attrs::new(attrs).iter() {
            if self.is_derive_attr(ctx, attr) {
                let mut diagnostics = Vec::new();
                derive_attr(
                    attr,
                    &mut out.derives,
                    &mut diagnostics,
                    self.items,
                    ctx.module,
                );
                self.items.diagnostics.extend(diagnostics);
            } else if attr_name(attr) == Some("repr") {
                repr_attr(
                    attr,
                    &mut out.hints,
                    &mut out.repr_align,
                    &mut out.repr_pack,
                    &mut self.items.diagnostics,
                );
            } else if !is_union && attr_name(attr) == Some("non_exhaustive") {
                out.non_exhaustive |= non_exhaustive_attr(attr, &mut self.items.diagnostics);
            } else if is_core && let Some(name) = lang_attr(attr) {
                out.lang = Some(name);
            } else {
                check_attr(attr, &mut self.items.diagnostics);
            }
        }
        out
    }

    /// Records the struct, union or enum `id`, declared at `node`.
    pub(super) fn register_adt(
        &mut self,
        ctx: Ctx,
        id: StructId,
        node: NodeId,
        lang: Option<Symbol>,
        derives: Vec<(Derive, TextRange)>,
    ) {
        if let Some(lang) = lang {
            self.items.lang_enums.insert(lang, id);
        }
        for (derive, range) in derives {
            self.derives.push((ctx, id, derive, range, node));
        }
        self.adt_ids.insert((ctx.file, node), id);
        self.ctors.push((ctx, id, node));
    }

    pub(super) fn collect_struct(&mut self, ctx: Ctx, s: ast::Struct<'_>) {
        let AdtAttrs {
            derives,
            non_exhaustive,
            lang,
            hints,
            repr_align,
            repr_pack,
        } = self.adt_attrs(ctx, s.attrs(), false);
        let vis = self.visibility(ctx, s.visibility());
        let Some(name) = s.name() else {
            return;
        };
        let diagnostics = &mut self.items.diagnostics;
        let generics = collect_generics(
            s.generic_param_list(),
            s.where_clause(),
            Defaults::Struct,
            diagnostics,
        );
        let (kind, fields) = self.collect_fields(
            ctx,
            s.record_field_list(),
            s.tuple_field_list(),
            false,
            false,
        );
        let repr_c = struct_repr(&hints, &mut self.items.diagnostics);
        if repr_pack.is_some() && hints.iter().any(|(h, _)| h.as_str() == "align") {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "packed structs cannot have an alignment hint",
            ));
        }
        let repr_transparent = hints.iter().any(|(hint, _)| hint.as_str() == "transparent");
        if repr_transparent && hints.iter().any(|(hint, _)| hint.as_str() != "transparent") {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "transparent structs cannot have other repr hints",
            ));
        }
        let name_range = name.syntax().text_range();
        let id = self.items.structs.alloc(Struct {
            is_union: false,
            non_exhaustive,
            name: Symbol::intern(name.text()),
            generics,
            kind,
            fields: fields.into(),
            variants: None,
            repr: None,
            repr_c,
            repr_transparent,
            repr_align,
            repr_pack,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            name_range,
            def_range: TextRange::new(def_start(s.syntax()), name_range.end()),
        });
        self.register_adt(ctx, id, s.syntax().id(), lang, derives);
    }

    pub(super) fn collect_union(&mut self, ctx: Ctx, s: ast::Union<'_>) {
        let AdtAttrs {
            derives,
            non_exhaustive: _,
            lang,
            hints,
            repr_align,
            repr_pack,
        } = self.adt_attrs(ctx, s.attrs(), true);
        let vis = self.visibility(ctx, s.visibility());
        let Some(name) = s.name() else {
            return;
        };
        for (derive, range) in &derives {
            if !matches!(derive, Derive::Copy | Derive::Clone | Derive::Eq) {
                unsupported(&mut self.items.diagnostics, *range, "this union derive");
            }
        }
        let diagnostics = &mut self.items.diagnostics;
        let generics = collect_generics(
            s.generic_param_list(),
            s.where_clause(),
            Defaults::Struct,
            diagnostics,
        );
        let (kind, fields) = self.collect_fields(ctx, s.record_field_list(), None, false, true);
        let repr_c = struct_repr(&hints, &mut self.items.diagnostics);
        if hints.iter().any(|(hint, _)| hint.as_str() == "transparent") {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "transparent unions are not supported",
            ));
        }
        if repr_c && hints.iter().any(|(h, _)| h.as_str() == "Rust") {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "conflicting representation hints",
            ));
        }
        if fields.is_empty() {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "unions cannot have zero fields",
            ));
        }
        if repr_pack.is_some() && hints.iter().any(|(hint, _)| hint.as_str() == "align") {
            self.items.diagnostics.push(Diagnostic::new(
                s.syntax().text_range(),
                "packed unions cannot have an alignment hint",
            ));
        }
        let name_range = name.syntax().text_range();
        let id = self.items.structs.alloc(Struct {
            is_union: true,
            non_exhaustive: false,
            name: Symbol::intern(name.text()),
            generics,
            kind,
            fields: fields.into(),
            variants: None,
            repr: None,
            repr_c,
            repr_transparent: false,
            repr_align,
            repr_pack,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            name_range,
            def_range: TextRange::new(def_start(s.syntax()), name_range.end()),
        });
        self.register_adt(ctx, id, s.syntax().id(), lang, derives);
    }

    /// The fields of a struct or variant, and so its kind. A variant's
    /// fields are as visible as its enum, and may not say otherwise.
    pub(super) fn collect_fields(
        &mut self,
        ctx: Ctx,
        record: Option<ast::RecordFieldList<'_>>,
        tuple: Option<ast::TupleFieldList<'_>>,
        in_variant: bool,
        in_union: bool,
    ) -> (StructKind, Vec<Field>) {
        let mut fields = Vec::new();
        let field_vis = |this: &mut Self, vis: Option<ast::Visibility<'_>>| {
            if !in_variant {
                return this.visibility(ctx, vis);
            }
            if let Some(vis) = vis {
                this.items.diagnostics.push(Diagnostic::new(
                    vis.syntax().text_range(),
                    "visibility qualifiers are not permitted here",
                ));
            }
            Visibility::Public
        };
        let kind = if let Some(list) = record {
            for field in list.fields() {
                if !item_enabled(field.syntax(), &mut self.items.diagnostics) {
                    continue;
                }
                if in_union {
                    let attrs = crate::cfg::Attrs::new(field.attrs());
                    for attr in attrs.iter().filter(|a| attr_name(*a) != Some("cfg")) {
                        check_attr(attr, &mut self.items.diagnostics);
                    }
                } else {
                    check_inert_attrs(field.attrs(), &mut self.items.diagnostics);
                }
                let vis = field_vis(self, field.visibility());
                let diagnostics = &mut self.items.diagnostics;
                let Some(field_name) = field.name() else {
                    continue;
                };
                let field_name_range = field_name.syntax().text_range();
                let field_name = Symbol::intern(field_name.text());
                let def_range =
                    TextRange::new(def_start(field.syntax()), field.syntax().text_range().end());
                if fields.iter().any(|f: &Field| f.name == field_name) {
                    diagnostics.push(Diagnostic::new(
                        def_range,
                        format!("field `{field_name}` is already declared"),
                    ));
                    continue;
                }
                let mut ty = lower_type(field.ty(), diagnostics);
                reject_impl_trait(&mut ty, FIELD_TYPES, diagnostics);
                fields.push(Field {
                    name: field_name,
                    ty,
                    vis,
                    range: field
                        .ty()
                        .map_or(field_name_range, |t| t.syntax().text_range()),
                    name_range: field_name_range,
                    def_range,
                });
            }
            StructKind::Record
        } else if let Some(list) = tuple {
            for field in list.fields() {
                if !item_enabled(field.syntax(), &mut self.items.diagnostics) {
                    continue;
                }
                let i = fields.len();
                check_inert_attrs(field.attrs(), &mut self.items.diagnostics);
                let vis = field_vis(self, field.visibility());
                let range = field.syntax().text_range();
                let diagnostics = &mut self.items.diagnostics;
                let mut ty = lower_type(field.ty(), diagnostics);
                reject_impl_trait(&mut ty, FIELD_TYPES, diagnostics);
                fields.push(Field {
                    name: Symbol::intern(&i.to_string()),
                    ty,
                    vis,
                    range: field.ty().map_or(range, |t| t.syntax().text_range()),
                    name_range: range,
                    def_range: range,
                });
            }
            StructKind::Tuple
        } else {
            StructKind::Unit
        };
        (kind, fields)
    }

    pub(super) fn collect_enum(&mut self, ctx: Ctx, e: ast::Enum<'_>) {
        let AdtAttrs {
            mut derives,
            non_exhaustive,
            lang,
            hints,
            repr_align,
            repr_pack,
        } = self.adt_attrs(ctx, e.attrs(), false);
        let vis = self.visibility(ctx, e.visibility());
        let Some(name) = e.name() else {
            return;
        };
        let generics = collect_generics(
            e.generic_param_list(),
            e.where_clause(),
            Defaults::Struct,
            &mut self.items.diagnostics,
        );
        let def_range = TextRange::new(def_start(e.syntax()), name.syntax().text_range().end());
        let enabled_variants: Vec<_> = e
            .variant_list()
            .into_iter()
            .flat_map(|l| l.variants())
            .filter(|v| item_enabled(v.syntax(), &mut self.items.diagnostics))
            .collect();
        let all_variants = enabled_variants.iter().copied();
        let has_fields = all_variants
            .clone()
            .any(|v| v.record_field_list().is_some() || v.tuple_field_list().is_some());
        let repr = enum_repr(
            &hints,
            has_fields,
            all_variants.clone().next().is_none(),
            &mut self.items.diagnostics,
        );
        let repr_name = repr.map_or("isize", |r| r.as_str());
        let values = int_range(repr_name);
        // Whether a discriminant is an expression other than a literal,
        // whose value is known only once constants are evaluated: then
        // duplicates are found after evaluation.
        let computed = all_variants
            .clone()
            .any(|v| v.expr().is_some_and(|e| discriminant_value(e).is_none()));
        let strukt = StructId::from_raw(self.items.structs.len() as u32);
        let generic_names: Vec<Symbol> = generics.params.iter().map(|p| p.name).collect();
        let mut variants: Vec<Variant> = Vec::new();
        // Their items are collected once the enum has its id.
        let mut discriminant_bodies = Vec::new();
        // The next discriminant, `None` past the type's maximum.
        let mut next = Some(Discriminant::Value(0));
        // Whether a discriminant is written, which rustc allows on an
        // enum with fields only with an integer `repr`.
        let mut written = false;
        let mut duplicates = Vec::new();
        // `#[default]` on variants: the variant's index, the attribute's
        // range and whether it has a value, and the name's range.
        let mut defaults: Vec<(u32, TextRange, bool, TextRange)> = Vec::new();
        for v in enabled_variants {
            let mut variant_non_exhaustive = false;
            let mut marked = Vec::new();
            let attrs = crate::cfg::Attrs::new(v.attrs());
            self.items.diagnostics.extend(
                attrs
                    .errors
                    .iter()
                    .map(|(r, m)| Diagnostic::new(*r, m.clone())),
            );
            for attr in attrs.iter() {
                if attr_name(attr) == Some("default") {
                    let meta = attr.meta();
                    let has_value = meta.is_some_and(|m| {
                        m.token_tree().is_some()
                            || m.syntax()
                                .children_with_tokens()
                                .any(|t| t.kind() == SyntaxKind::EQ)
                    });
                    let name = meta
                        .and_then(|m| m.path())
                        .map_or(attr.syntax().text_range(), |p| p.syntax().text_range());
                    marked.push((attr.syntax().text_range(), has_value, name));
                } else if attr_name(attr) == Some("non_exhaustive") {
                    variant_non_exhaustive |=
                        non_exhaustive_attr(attr, &mut self.items.diagnostics);
                } else {
                    check_attr(attr, &mut self.items.diagnostics);
                }
            }
            if let Some(vis) = v.visibility() {
                self.items.diagnostics.push(Diagnostic::new(
                    vis.syntax().text_range(),
                    "visibility qualifiers are not permitted here",
                ));
            }
            let Some(v_name) = v.name() else {
                continue;
            };
            let (kind, fields) = self.collect_fields(
                ctx,
                v.record_field_list(),
                v.tuple_field_list(),
                true,
                false,
            );
            let name_range = v_name.syntax().text_range();
            let v_name = Symbol::intern(v_name.text());
            let v_range = TextRange::new(def_start(v.syntax()), v.syntax().text_range().end());
            let overflow_literal = v
                .expr()
                .and_then(|expr| {
                    discriminant_value(expr)
                        .map(|(negative, magnitude, suffix)| (expr, negative, magnitude, suffix))
                })
                .filter(|(_, negative, magnitude, suffix)| {
                    if *negative && repr_name.starts_with('u') {
                        return false;
                    }
                    if suffix
                        .as_ref()
                        .is_some_and(|(name, _)| name.as_str() != repr_name)
                    {
                        return false;
                    }
                    let value = if *negative {
                        0i128.checked_sub_unsigned(*magnitude)
                    } else {
                        i128::try_from(*magnitude).ok()
                    };
                    value.is_none_or(|value| !values.contains(&value))
                        && !(value.is_none() && repr_name == "u128" && !negative)
                });
            let lint_level = overflow_literal.map_or(crate::LintLevel::Deny, |(expr, _, _, _)| {
                self.items.lint_level(
                    ctx.module,
                    ctx.file,
                    expr.syntax().id(),
                    "overflowing_literals",
                )
            });
            let mut lint_warning = None;
            if lint_level == crate::LintLevel::Expect
                && let Some((expr, _, _, _)) = overflow_literal
            {
                self.items.fulfill_lint_expectation(
                    ctx.module,
                    ctx.file,
                    expr.syntax().id(),
                    "overflowing_literals",
                );
            }
            let diagnostics = &mut self.items.diagnostics;
            let placeholder = next.unwrap_or(Discriminant::Value(0));
            // An expression, which becomes an anonymous constant.
            let mut anonymous = None;
            let mut discriminant = match v.expr() {
                Some(expr) => {
                    written = true;
                    let range = expr.syntax().text_range();
                    match discriminant_value(expr) {
                        Some((_, _, Some((suffix, at)))) if suffix.as_str() != repr_name => {
                            diagnostics.push(Diagnostic::new(at, "mismatched types"));
                            placeholder
                        }
                        Some((true, _, _)) if repr_name.starts_with('u') => {
                            diagnostics.push(Diagnostic::new(
                                range,
                                format!("cannot apply unary operator `-` to type `{repr_name}`"),
                            ));
                            placeholder
                        }
                        Some((negative, value, _)) => {
                            let magnitude = value;
                            let value = if negative {
                                0i128.checked_sub_unsigned(value)
                            } else {
                                i128::try_from(value).ok()
                            };
                            Discriminant::Value(match value {
                                Some(value) if values.contains(&value) => value,
                                None if repr_name == "u128" && !negative => {
                                    unsupported(
                                        diagnostics,
                                        range,
                                        "discriminants above `i128::MAX`",
                                    );
                                    0
                                }
                                _ => {
                                    let message = format!("literal out of range for `{repr_name}`");
                                    match lint_level {
                                        crate::LintLevel::Deny | crate::LintLevel::Forbid => {
                                            diagnostics.push(Diagnostic::new(range, message));
                                            0
                                        }
                                        level => {
                                            if level == crate::LintLevel::Warn {
                                                lint_warning = Some(Diagnostic {
                                                    file: ctx.file,
                                                    range,
                                                    message,
                                                });
                                            }
                                            let bits = repr_name
                                                .trim_start_matches(['i', 'u'])
                                                .parse::<u32>()
                                                .unwrap_or(usize::BITS);
                                            let bits_value = if negative {
                                                magnitude.wrapping_neg()
                                            } else {
                                                magnitude
                                            };
                                            let masked = bits_value & (u128::MAX >> (128 - bits));
                                            if repr_name.starts_with('i') {
                                                ((masked << (128 - bits)) as i128) >> (128 - bits)
                                            } else {
                                                masked as i128
                                            }
                                        }
                                    }
                                }
                            })
                        }
                        None => {
                            if !generic_in_discriminant(expr, &generic_names, diagnostics) {
                                anonymous = Some(range);
                            }
                            placeholder
                        }
                    }
                }
                None => match next {
                    Some(value) => value,
                    None => {
                        diagnostics
                            .push(Diagnostic::new(name_range, "enum discriminant overflowed"));
                        // As rustc, wrapped around.
                        Discriminant::Value(*values.start())
                    }
                },
            };
            if !computed
                && variants.iter().any(|p| p.discriminant == discriminant)
                && !duplicates.contains(&discriminant)
                && let Discriminant::Value(value) = discriminant
            {
                duplicates.push(discriminant);
                diagnostics.push(Diagnostic::new(
                    def_range,
                    format!("discriminant value `{value}` assigned more than once"),
                ));
            }
            if variants.iter().any(|p| p.name == v_name) {
                diagnostics.push(Diagnostic::new(
                    name_range,
                    format!("the name `{v_name}` is defined multiple times"),
                ));
                continue;
            }
            if let Some(warning) = lint_warning {
                self.items.record_lint_warning(warning);
            }
            if let (Some(range), Some(expr)) = (anonymous, v.expr()) {
                let konst = self.items.consts.alloc(Const {
                    name: None,
                    ty: TypeRef::Path(Path::single(Symbol::intern(repr_name))),
                    ty_range: range,
                    loc: ItemLoc {
                        module: ctx.module,
                        file: ctx.file,
                        vis: Visibility::Public,
                    },
                    owner: None,
                    node: v.syntax().id(),
                    has_body: true,
                    def_range: range,
                    item_range: range,
                    discriminant: Some((strukt, variants.len() as u32)),
                    is_static: None,
                    extern_symbol: None,
                    export_symbol: None,
                    link_section: None,
                    used: false,
                    specialization: false,
                    anon: None,
                    macro_scope: self.macro_scope,
                });
                discriminant = Discriminant::Const { konst, offset: 0 };
                discriminant_bodies.push((expr.syntax().id(), konst));
            }
            next = match discriminant {
                Discriminant::Value(value) => value
                    .checked_add(1)
                    .filter(|n| values.contains(n))
                    .map(Discriminant::Value),
                // Overflow is found once the constant's value is known.
                Discriminant::Const { konst, offset } => Some(Discriminant::Const {
                    konst,
                    offset: offset + 1,
                }),
            };
            let index = variants.len() as u32;
            defaults.extend(marked.into_iter().map(|(a, v, n)| (index, a, v, n)));
            variants.push(Variant {
                non_exhaustive: variant_non_exhaustive,
                name: v_name,
                kind,
                fields: fields.into(),
                discriminant,
                name_range,
                def_range: v_range,
            });
        }
        if written && has_fields && repr.is_none() {
            self.items.diagnostics.push(Diagnostic::new(
                def_range,
                "`#[repr(inttype)]` must be specified for enums with explicit discriminants and non-unit variants",
            ));
        }
        let name_range = name.syntax().text_range();
        let id = self.items.structs.alloc(Struct {
            is_union: false,
            non_exhaustive,
            name: Symbol::intern(name.text()),
            generics,
            kind: StructKind::Record,
            fields: Box::default(),
            variants: Some(variants.into()),
            repr,
            repr_c: hints.iter().any(|(h, _)| h.as_str() == "C"),
            repr_transparent: false,
            repr_align,
            repr_pack,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            name_range,
            def_range,
        });
        for (node, konst) in discriminant_bodies {
            self.collect_body_items(ctx, node, BodyOwner::Const(konst));
        }
        let derives_default = derives.iter().find(|(d, _)| *d == Derive::Default);
        let mut default_ok = true;
        match derives_default {
            // `#[default]` is the derive's helper attribute: without it,
            // an unknown attribute.
            None => {
                for &(_, _, _, name) in &defaults {
                    self.items.diagnostics.push(Diagnostic::new(
                        name,
                        "cannot find attribute `default` in this scope",
                    ));
                }
            }
            Some(&(_, at)) => {
                let variants = self.items.structs[id]
                    .variants
                    .as_deref()
                    .unwrap_or_default();
                for &(_, attr, has_value, _) in &defaults {
                    if has_value {
                        self.items.diagnostics.push(Diagnostic::new(
                            attr,
                            "`#[default]` attribute does not accept a value",
                        ));
                    }
                }
                match defaults.as_slice() {
                    [] => {
                        self.items.diagnostics.push(Diagnostic::new(
                            at,
                            "`#[derive(Default)]` on enum with no `#[default]`",
                        ));
                        default_ok = false;
                    }
                    &[(v, ..)] => {
                        let variant = &variants[v as usize];
                        if variant.non_exhaustive {
                            self.items.diagnostics.push(Diagnostic::new(
                                variant.name_range,
                                "default enum variant cannot be non-exhaustive",
                            ));
                            default_ok = false;
                        } else if variant.kind == StructKind::Unit {
                            self.items.default_variants.insert(id, v);
                        } else {
                            self.items.diagnostics.push(Diagnostic::new(
                                variant.name_range,
                                "the `#[default]` attribute may only be used on unit enum variants",
                            ));
                            default_ok = false;
                        }
                    }
                    _ => {
                        self.items
                            .diagnostics
                            .push(Diagnostic::new(at, "multiple declared defaults"));
                        default_ok = false;
                    }
                }
            }
        }
        if !default_ok {
            derives.retain(|(derive, _)| *derive != Derive::Default);
        }
        self.register_adt(ctx, id, e.syntax().id(), lang, derives);
    }

    /// A function for each tuple struct's and tuple variant's
    /// constructor, with the struct's generics, its fields as parameters
    /// and the struct as its type: what the constructor's path is as a
    /// value (`.map(Some)`), as rustc's constructors are functions.
    pub(super) fn make_ctors(&mut self) {
        let ctors = std::mem::take(&mut self.ctors);
        for (ctx, strukt, node) in ctors {
            let s = &self.items.structs[strukt];
            let variants: Vec<(u32, Symbol, TextRange, Box<[Field]>)> = match &s.variants {
                None if s.kind == StructKind::Tuple => {
                    vec![(0, s.name, s.name_range, s.fields.clone())]
                }
                None => Vec::new(),
                Some(variants) => variants
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.kind == StructKind::Tuple)
                    .map(|(i, v)| (i as u32, v.name, v.name_range, v.fields.clone()))
                    .collect(),
            };
            if variants.is_empty() {
                continue;
            }
            let generics = Generics {
                params: s
                    .generics
                    .params
                    .iter()
                    .map(|p| GenericParam {
                        default: None,
                        ..p.clone()
                    })
                    .collect(),
                ..s.generics.clone()
            };
            let mut self_path = Path::single(s.name);
            self_path.ranges = Box::new([s.name_range]);
            if !generics.params.is_empty() || !generics.lifetimes.is_empty() {
                self_path.args = Box::new([Some(GenericArgs {
                    bounds: Box::default(),
                    lifetimes: generics
                        .lifetimes
                        .iter()
                        .map(|l| LifetimeRef {
                            name: l.name,
                            range: l.range,
                        })
                        .collect(),
                    types: generics
                        .params
                        .iter()
                        .map(|p| TypeRef::Path(Path::single(p.name)))
                        .collect(),
                    ranges: generics.params.iter().map(|p| p.range).collect(),
                    bindings: Box::default(),
                    range: s.generics.range,
                    parenthesized: false,
                    bound_lifetimes: Box::default(),
                })]);
            }
            for (v, name, range, fields) in variants {
                let params: Box<[Param]> = fields
                    .iter()
                    .map(|f| Param {
                        ty: f.ty.clone(),
                        name: None,
                        range: f.range,
                        whole: f.def_range,
                    })
                    .collect();
                let function = self.items.functions.alloc(Function {
                    name,
                    generics: generics.clone(),
                    params,
                    ret: TypeRef::Path(self_path.clone()),
                    ret_range: range,
                    loc: ItemLoc {
                        module: ctx.module,
                        file: ctx.file,
                        vis: Visibility::Public,
                    },
                    is_unsafe: false,
                    target_features: None,
                    link_name: None,
                    link_section: None,
                    is_extern: false,
                    abi: Abi::Rust,
                    is_const: true,
                    is_async: false,
                    is_naked: false,
                    inherits_overflow_checks: false,
                    const_unstable: false,
                    precise_live_drops: false,
                    intrinsic: None,
                    legacy_const_generics: Box::default(),
                    is_variadic: false,
                    track_caller: false,
                    inline: None,
                    cold: false,
                    do_not_const_check: false,
                    owner: None,
                    has_self: false,
                    has_body: true,
                    node,
                    name_range: range,
                    def_range: range,
                    sig_range: range,
                    item_range: range,
                    param_list: range,
                    derived: None,
                    ctor: Some((strukt, v)),
                    opaques: Box::default(),
                    macro_scope: None,
                });
                self.items.ctor_fns.insert((strukt, v), function);
            }
        }
    }

    pub(super) fn expand_derives(&mut self) {
        let derives = std::mem::take(&mut self.derives);
        let copy: rustc_hash::FxHashSet<StructId> = derives
            .iter()
            .filter(|d| d.2 == Derive::Copy)
            .map(|d| d.1)
            .collect();
        for &(ctx, strukt, derive, range, node) in &derives {
            let data = &self.items.structs[strukt];
            let copies = derive == Derive::Clone
                && (data.is_union || data.generics.params.is_empty() && copy.contains(&strukt));
            self.derive(ctx, strukt, derive, copies, range, node);
        }
    }

    /// The `impl` block `#[derive(Tr)]` (written at `range`) makes for
    /// struct `strukt`, whose node is `node`: rustc's `impl<T: Clone>
    /// Clone for S<T>`, with a method whose body is made from the fields.
    pub(super) fn derive(
        &mut self,
        ctx: Ctx,
        strukt: StructId,
        derive: Derive,
        copies: bool,
        range: TextRange,
        node: NodeId,
    ) {
        let s = &self.items.structs[strukt];
        let (module, name) = match derive {
            Derive::Clone => ("clone", "Clone"),
            Derive::Copy => ("marker", "Copy"),
            Derive::PartialEq => ("cmp", "PartialEq"),
            Derive::Eq => ("cmp", "Eq"),
            Derive::PartialOrd => ("cmp", "PartialOrd"),
            Derive::Ord => ("cmp", "Ord"),
            Derive::Default => ("default", "Default"),
            Derive::Debug => ("fmt", "Debug"),
            Derive::Hash => ("hash", "Hash"),
        };
        // rustc's `Default` for an enum bounds no parameters: its
        // default variant has no fields.
        let bounds_params = !(derive == Derive::Default && s.is_enum());
        let trait_path = core_path(module, name);
        let bound = Bound {
            bound_lifetimes: Box::default(),
            path: trait_path,
            range,
        };
        let params: Box<[GenericParam]> = s
            .generics
            .params
            .iter()
            .map(|p| GenericParam {
                name: p.name,
                range: p.range,
                default: None,
                synthetic: false,
                kind: p.kind.clone(),
                maybe_unsized: p.maybe_unsized,
                may_dangle: false,
            })
            .collect();
        // As rustc expands it: each parameter's own bounds and the
        // trait's, then the struct's `where` clause.
        let inline = |p: &WherePredicate| {
            p.ty_range.end() <= s.generics.range.end()
                && matches!(&p.ty, TypeRef::Path(path)
                    if path.args.iter().all(Option::is_none)
                        && params.iter().any(|param| !param.is_const() && path.as_name() == Some(param.name)))
        };
        let mut predicates = Vec::new();
        for param in params.iter().filter(|p| !p.is_const()) {
            let ty = TypeRef::Path(Path::single(param.name));
            predicates.extend(
                s.generics
                    .predicates
                    .iter()
                    .filter(|p| inline(p) && matches!(&p.ty, TypeRef::Path(path)
                        if path.as_name() == Some(param.name) && path.args.iter().all(Option::is_none)))
                    .cloned(),
            );
            if bounds_params {
                predicates.push(WherePredicate {
                    ty,
                    ty_range: param.range,
                    bound: bound.clone(),
                });
            }
        }
        if (s.is_union && derive == Derive::Clone)
            || (s.repr_pack.is_some() && !matches!(derive, Derive::Default | Derive::Copy))
        {
            for param in params.iter().filter(|p| !p.is_const()) {
                predicates.push(WherePredicate {
                    ty: TypeRef::Path(Path::single(param.name)),
                    ty_range: param.range,
                    bound: Bound {
                        path: core_path("marker", "Copy"),
                        range,
                        bound_lifetimes: Box::default(),
                    },
                });
            }
        }
        predicates.extend(s.generics.predicates.iter().filter(|p| !inline(p)).cloned());
        // And the trait for each field type's associated types of the
        // parameters (`T::Out`), which a bound on `T` cannot give.
        let mut projections = Vec::new();
        let variant_fields = s.variants.iter().flatten().flat_map(|v| v.fields.iter());
        for field in s.fields.iter().chain(variant_fields) {
            if bounds_params {
                param_projections(&field.ty, &params, &mut projections);
            }
        }
        for ty in projections {
            predicates.push(WherePredicate {
                ty,
                ty_range: range,
                bound: bound.clone(),
            });
        }
        let mut self_path = Path::single(s.name);
        self_path.ranges = Box::new([s.name_range]);
        if !params.is_empty() || !s.generics.lifetimes.is_empty() {
            self_path.args = Box::new([Some(GenericArgs {
                bounds: Box::default(),
                lifetimes: s
                    .generics
                    .lifetimes
                    .iter()
                    .map(|l| LifetimeRef {
                        name: l.name,
                        range: l.range,
                    })
                    .collect(),
                types: params
                    .iter()
                    .map(|p| TypeRef::Path(Path::single(p.name)))
                    .collect(),
                ranges: params.iter().map(|p| p.range).collect(),
                bindings: Box::default(),
                range: s.generics.range,
                parenthesized: false,
                bound_lifetimes: Box::default(),
            })]);
        }
        let generics = Generics {
            params,
            lifetimes: s.generics.lifetimes.clone(),
            predicates: predicates.into(),
            outlives: s.generics.outlives.clone(),
            type_outlives: s.generics.type_outlives.clone(),
            range: s.generics.range,
        };
        let name_range = s.name_range;
        let id = self.items.impls.alloc(Impl {
            generics,
            trait_ref: Some(bound),
            trait_: None,
            is_unsafe: false,
            self_ty: TypeRef::Path(self_path),
            self_range: name_range,
            def_range: range,
            module: ctx.module,
            file: ctx.file,
            target: None,
            functions: Vec::new(),
            consts: Vec::new(),
            types: Vec::new(),
        });
        let self_ty = || TypeRef::Path(Path::single(kw::SelfUpper));
        let self_ref = || Param {
            ty: TypeRef::Ref {
                lifetime: None,
                amp: range,
                mutable: false,
                pointee: Box::new(self_ty()),
            },
            name: None,
            range,
            whole: range,
        };
        // `hash<__H: Hasher>`'s parameter.
        let mut method_generics = Generics::default();
        let (method, params, ret) = match derive {
            Derive::Copy => return,
            // `hash<__H: Hasher>(&self, state: &mut __H)`
            Derive::Hash => {
                let h = Symbol::intern("__H");
                method_generics = Generics {
                    params: Box::new([GenericParam {
                        name: h,
                        range,
                        default: None,
                        synthetic: false,
                        kind: ParamKind::Type,
                        maybe_unsized: false,
                        may_dangle: false,
                    }]),
                    predicates: Box::new([WherePredicate {
                        ty: TypeRef::Path(Path::single(h)),
                        ty_range: range,
                        bound: Bound {
                            bound_lifetimes: Box::default(),
                            path: core_path("hash", "Hasher"),
                            range,
                        },
                    }]),
                    ..Generics::default()
                };
                let state = Param {
                    ty: TypeRef::Ref {
                        lifetime: None,
                        amp: range,
                        mutable: true,
                        pointee: Box::new(TypeRef::Path(Path::single(h))),
                    },
                    name: Some(Symbol::intern("state")),
                    range,
                    whole: range,
                };
                ("hash", vec![self_ref(), state], TypeRef::unit())
            }
            Derive::Clone => ("clone", vec![self_ref()], self_ty()),
            Derive::PartialEq => (
                "eq",
                vec![self_ref(), self_ref()],
                TypeRef::Path(Path::single(Symbol::intern("bool"))),
            ),
            Derive::Eq => (
                "assert_receiver_is_total_eq",
                vec![self_ref()],
                TypeRef::unit(),
            ),
            Derive::PartialOrd => {
                // `Option<Ordering>`
                let mut option = core_path("option", "Option");
                // On the last segment: `::core::option::Option`, or
                // `crate::option::Option` in `core`.
                let leading = std::iter::repeat_n(None, option.segments.len() - 1);
                option.args = leading
                    .chain([Some(GenericArgs {
                        bounds: Box::default(),
                        lifetimes: Box::default(),
                        types: Box::new([TypeRef::Path(core_path("cmp", "Ordering"))]),
                        ranges: Box::new([range]),
                        bindings: Box::default(),
                        range,
                        parenthesized: false,
                        bound_lifetimes: Box::default(),
                    })])
                    .collect();
                (
                    "partial_cmp",
                    vec![self_ref(), self_ref()],
                    TypeRef::Path(option),
                )
            }
            Derive::Ord => (
                "cmp",
                vec![self_ref(), self_ref()],
                TypeRef::Path(core_path("cmp", "Ordering")),
            ),
            Derive::Default => ("default", Vec::new(), self_ty()),
            // `fmt(&self, f: &mut Formatter<'_>) -> fmt::Result`
            Derive::Debug => {
                let formatter = Param {
                    ty: TypeRef::Ref {
                        lifetime: None,
                        amp: range,
                        mutable: true,
                        pointee: Box::new(TypeRef::Path(core_path("fmt", "Formatter"))),
                    },
                    name: Some(Symbol::intern("f")),
                    range,
                    whole: range,
                };
                (
                    "fmt",
                    vec![self_ref(), formatter],
                    TypeRef::Path(core_path("fmt", "Result")),
                )
            }
        };
        let has_self = !params.is_empty();
        let function = self.items.functions.alloc(Function {
            name: Symbol::intern(method),
            generics: method_generics,
            params: params.into(),
            ret,
            ret_range: range,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis: Visibility::Public,
            },
            is_unsafe: false,
            target_features: None,
            link_name: None,
            link_section: None,
            is_extern: false,
            abi: Abi::Rust,
            is_const: false,
            is_async: false,
            is_naked: false,
            inherits_overflow_checks: false,
            const_unstable: false,
            precise_live_drops: false,
            intrinsic: None,
            legacy_const_generics: Box::default(),
            track_caller: false,
            inline: None,
            cold: false,
            do_not_const_check: false,
            is_variadic: false,
            owner: Some(Owner::Impl(id)),
            has_self,
            has_body: true,
            node,
            name_range: range,
            def_range: range,
            sig_range: range,
            item_range: range,
            param_list: range,
            derived: Some((strukt, if copies { Derive::Copy } else { derive })),
            ctor: None,
            opaques: Box::default(),
            macro_scope: None,
        });
        self.items.impls[id].functions.push(function);
    }
}
