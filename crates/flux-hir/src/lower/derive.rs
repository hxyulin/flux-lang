//! The method bodies `#[derive]` makes.

use super::*;

/// The method `method` of the lang trait `lang`.
fn lang_method(items: &ItemTree, lang: &str, method: &str) -> Res {
    match items.lang_traits.get(&Symbol::intern(lang)) {
        Some(&t) => Res::Assoc {
            ty: None,
            trait_: Some(t),
            name: Symbol::intern(method),
        },
        None => Res::Err,
    }
}

/// The shapes the derives share.
impl Ctx<'_> {
    /// The parameters of derived method `data`, `self` and `other` if it
    /// has two, and their bindings.
    fn receivers(&mut self, data: &crate::Function, other: &str) -> (Vec<PatId>, Vec<BindingId>) {
        [kw::SelfLower, Symbol::intern(other)]
            .into_iter()
            .take(data.params.len())
            .map(|name| self.bind(name, data.def_range))
            .unzip()
    }

    fn bind(&mut self, name: Symbol, at: TextRange) -> (PatId, BindingId) {
        let binding = self.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        (
            self.alloc_pat(Pat::Bind { binding, sub: None }, at),
            binding,
        )
    }

    /// `let name = init;`, into `stmts`.
    fn let_(
        &mut self,
        stmts: &mut Vec<Stmt>,
        name: &str,
        init: ExprId,
        at: TextRange,
    ) -> BindingId {
        let (pat, binding) = self.bind(Symbol::intern(name), at);
        stmts.push(Stmt::Let {
            pat,
            ty: None,
            init: Some(init),
            else_branch: None,
        });
        binding
    }

    fn local(&mut self, binding: BindingId, at: TextRange) -> ExprId {
        self.alloc_expr(Expr::Path(Res::Local(binding)), at)
    }

    fn borrow(&mut self, expr: ExprId, at: TextRange) -> ExprId {
        let mutable = false;
        self.alloc_expr(Expr::Ref { mutable, expr }, at)
    }

    fn deref(&mut self, operand: ExprId, at: TextRange) -> ExprId {
        let op = ast::UnaryOp::Deref;
        self.alloc_expr(Expr::Unary { op, operand }, at)
    }

    fn binary(&mut self, op: BinaryOp, lhs: ExprId, rhs: ExprId, at: TextRange) -> ExprId {
        let expr = self.alloc_expr(Expr::Binary { op, lhs, rhs }, at);
        self.source_map.ops.insert(expr, at);
        expr
    }

    /// `all && lhs == rhs`, or the comparison alone if there is no `all`.
    fn and_equal(
        &mut self,
        all: Option<ExprId>,
        lhs: ExprId,
        rhs: ExprId,
        at: TextRange,
    ) -> ExprId {
        let equal = self.binary(BinaryOp::Cmp(CmpOp::Eq), lhs, rhs, at);
        match all {
            None => equal,
            Some(all) => self.binary(BinaryOp::Logic(LogicOp::And), all, equal, at),
        }
    }

    fn call(
        &mut self,
        callee: ExprId,
        args: impl IntoIterator<Item = ExprId>,
        at: TextRange,
    ) -> ExprId {
        let args = self.lists.alloc(args);
        self.alloc_expr(Expr::Call { callee, args }, at)
    }

    fn block(
        &mut self,
        stmts: impl IntoIterator<Item = Stmt>,
        tail: Option<ExprId>,
        at: TextRange,
    ) -> ExprId {
        let stmts = self.lists.alloc(stmts);
        let block = Expr::Block {
            stmts,
            tail,
            is_unsafe: false,
        };
        self.alloc_expr(block, at)
    }

    fn match_(
        &mut self,
        scrutinee: ExprId,
        arms: impl IntoIterator<Item = MatchArm>,
        at: TextRange,
    ) -> ExprId {
        let arms = self.lists.alloc(arms);
        self.alloc_expr(Expr::Match { scrutinee, arms }, at)
    }

    /// `match self { arms }`, or `match *self {}` without any, as a
    /// reference is never empty.
    fn match_self(&mut self, this: BindingId, arms: Vec<MatchArm>, at: TextRange) -> ExprId {
        let mut scrutinee = self.local(this, at);
        if arms.is_empty() {
            scrutinee = self.deref(scrutinee, at);
        }
        self.match_(scrutinee, arms, at)
    }

    /// The struct or variant `strukt`, `variant` built from the value of each
    /// of its `fields`.
    fn record(
        &mut self,
        strukt: StructId,
        variant: u32,
        fields: &[crate::Field],
        values: Vec<ExprId>,
        at: TextRange,
    ) -> ExprId {
        let record = Expr::Record {
            target: RecordTarget::Nominal(strukt, variant),
            fields: self.lists.alloc(fields.iter().map(|f| f.name).zip(values)),
            spread: None,
        };
        let id = self.alloc_expr(record, at);
        let names: Vec<TextRange> = fields.iter().map(|f| f.name_range).collect();
        self.source_map.expr_fields.insert(id, names);
        self.source_map.paths.insert(id, at);
        id
    }

    /// `binding.field`, at the field. Rust's derives for `packed` structs
    /// copy each field into aligned temporary storage.
    fn field_of(&mut self, binding: BindingId, field: &crate::Field, packed: bool) -> ExprId {
        let at = field.def_range;
        let expr = self.local(binding, at);
        let name = field.name;
        let place = self.alloc_expr(Expr::Field { expr, name }, at);
        self.source_map
            .expr_fields
            .insert(place, [field.name_range]);
        if packed {
            self.block([], Some(place), at)
        } else {
            place
        }
    }
}

/// The body of the method `#[derive]` makes for `strukt`, from its
/// fields: `S { a: Clone::clone(&self.a), .. }` for `Clone`,
/// `self.a == other.a && ..` for `PartialEq`, and a call of
/// `Eq::assert_receiver_is_total_eq(&self.a)` per field for `Eq`. Each
/// field's part is at the field, where rustc reports one that does not
/// implement the trait.
pub(super) fn derived_body(
    items: &ItemTree,
    function: FunctionId,
    strukt: StructId,
    derive: Derive,
) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    if matches!(derive, Derive::PartialOrd | Derive::Ord) {
        return derived_ord_body(items, function, strukt, derive);
    }
    if derive == Derive::Default {
        return derived_default_body(items, function, strukt);
    }
    if derive == Derive::Debug {
        return derived_debug_body(items, function, strukt);
    }
    if derive == Derive::Hash {
        return derived_hash_body(items, function, strukt);
    }
    if s.is_enum() {
        if derive == Derive::PartialEq
            && s.variants.as_deref().is_some_and(|v| v.len() > 1)
            && let Some(discriminant) = discriminant_value_fn(items, data.loc.module)
        {
            return derived_enum_eq_body(items, function, strukt, discriminant);
        }
        return derived_enum_body(items, function, strukt, derive);
    }
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let (params, bindings) = ctx.receivers(data, "other");
    let packed = s.repr_pack.is_some();
    // `Tr::method(&self.field)`, for the lang trait `lang`.
    let call = |ctx: &mut Ctx<'_>, lang: &str, method: &str, field: &crate::Field| {
        let at = field.def_range;
        let place = ctx.field_of(bindings[0], field, packed);
        let arg = ctx.borrow(place, at);
        let res = lang_method(items, lang, method);
        let callee = ctx.alloc_expr(Expr::Path(res), at);
        ctx.source_map.segments.insert(callee, at);
        ctx.call(callee, [arg], at)
    };
    let whole = s.name_range;
    let (stmts, tail) = match derive {
        Derive::Clone => {
            let values: Vec<ExprId> = s
                .fields
                .iter()
                .map(|f| call(&mut ctx, "clone", "clone", f))
                .collect();
            let record = ctx.record(strukt, 0, &s.fields, values, whole);
            (Vec::new(), Some(record))
        }
        Derive::PartialEq => {
            let mut all: Option<ExprId> = None;
            for f in s.fields.iter() {
                let lhs = ctx.field_of(bindings[0], f, packed);
                let rhs = ctx.field_of(bindings[1], f, packed);
                all = Some(ctx.and_equal(all, lhs, rhs, f.def_range));
            }
            let tail =
                all.unwrap_or_else(|| ctx.alloc_expr(Expr::Literal(Literal::Bool(true)), whole));
            (Vec::new(), Some(tail))
        }
        Derive::Eq if s.is_union => {
            // Prove the field bounds without reading an inactive field.
            let stmts = s
                .fields
                .iter()
                .map(|field| {
                    let at = field.def_range;
                    let ty = ctx.alloc_type(TypeRef::Path(Path {
                        edition: None,
                        bare_trait_object: None,
                        anchor: PathAnchor::DefinitionCrate(crate::CrateId(0)),
                        qself: None,
                        segments: ["cmp", "AssertParamIsEq"].map(Symbol::intern).into(),
                        ranges: Box::default(),
                        anchor_ranges: Box::default(),
                        args: Box::new([
                            None,
                            Some(crate::GenericArgs {
                                range: at,
                                types: Box::new([field.ty.clone()]),
                                ranges: Box::new([at]),
                                bounds: Box::default(),
                                lifetimes: Box::default(),
                                bindings: Box::default(),
                                parenthesized: false,
                                bound_lifetimes: Box::default(),
                            }),
                        ]),
                    }));
                    ctx.source_map.types.insert(ty, at);
                    Stmt::Let {
                        pat: ctx.alloc_pat(Pat::Wild, at),
                        ty: Some(ty),
                        init: None,
                        else_branch: None,
                    }
                })
                .collect();
            (stmts, None)
        }
        Derive::Eq => {
            let stmts = s
                .fields
                .iter()
                .map(|f| Stmt::Expr {
                    expr: call(&mut ctx, "total_eq", "assert_receiver_is_total_eq", f),
                    has_semicolon: true,
                })
                .collect();
            (stmts, None)
        }
        Derive::PartialOrd | Derive::Ord => unreachable!("made by `derived_ord_body`"),
        Derive::Default => unreachable!("made by `derived_default_body`"),
        Derive::Debug => unreachable!("made by `derived_debug_body`"),
        Derive::Hash => unreachable!("made by `derived_hash_body`"),
        Derive::Copy => {
            // `{ assert_param_is_clone(&self.a); ..; *self }`
            let res = assert_param_is_clone(items, data.loc.module);
            let mut stmts = Vec::new();
            // Copy the union as a whole so no inactive field is borrowed.
            for f in s.fields.iter().filter(|_| !s.is_union) {
                let at = f.def_range;
                let place = ctx.field_of(bindings[0], f, packed);
                let arg = ctx.borrow(place, at);
                let callee = ctx.alloc_expr(Expr::Path(res), at);
                let call = ctx.call(callee, [arg], at);
                stmts.push(Stmt::Expr {
                    expr: call,
                    has_semicolon: true,
                });
            }
            let this = ctx.local(bindings[0], whole);
            let copy = ctx.deref(this, whole);
            (stmts, Some(copy))
        }
    };
    let root = ctx.block(stmts, tail, whole);
    ctx.finish(params, root)
}

/// The physical core helper used to check every field of a derived `Clone`.
fn assert_param_is_clone(items: &ItemTree, module: ModuleId) -> Res {
    let anchor = PathAnchor::DefinitionCrate(crate::CrateId(0));
    let segments = ["clone", "assert_param_is_clone"]
        .map(Symbol::intern)
        .into();

    let path = Path {
        edition: None,
        bare_trait_object: None,
        anchor,
        qself: None,
        segments,
        ranges: Box::default(),
        anchor_ranges: Box::default(),
        args: Box::default(),
    };
    match items.resolve(module, &path, Ns::Values) {
        Ok(Resolved::Def(Def::Function(f))) => Res::Function(f),
        _ => Res::Err,
    }
}

/// `core::intrinsics::discriminant_value`, which derived code calls from
/// any crate, as rustc's derives do, though the module is private.
fn discriminant_value_fn(items: &ItemTree, module: ModuleId) -> Option<FunctionId> {
    let path = Path {
        edition: None,
        bare_trait_object: None,
        anchor: PathAnchor::DefinitionCrate(crate::CrateId(0)),
        qself: None,
        segments: ["intrinsics", "discriminant_value"]
            .map(Symbol::intern)
            .into(),
        ranges: Box::default(),
        anchor_ranges: Box::default(),
        args: Box::default(),
    };
    match items.resolve(module, &path, Ns::Values) {
        Ok(Resolved::Def(Def::Function(f)))
        | Err(ResolveError::Private {
            resolved: Resolved::Def(Def::Function(f)),
            ..
        }) => Some(f),
        _ => None,
    }
}

/// The discriminant of the enum `strukt` that `receiver` (a reference)
/// points to, as a value of its `repr` type, for derived `Hash`,
/// `PartialOrd` and `Ord`: `discriminant_value(receiver) as
/// core::primitive::isize`, as rustc expands it, or else a `match` on
/// the variants, `E::A(..) => 0isize`.
fn derived_discriminant(
    ctx: &mut Ctx<'_>,
    strukt: StructId,
    receiver: BindingId,
    at: TextRange,
) -> ExprId {
    let items = ctx.items;
    let s = &items.structs[strukt];
    let repr = s.repr.unwrap_or_else(|| Symbol::intern("isize"));
    let scrutinee = ctx.local(receiver, at);
    if let Some(function) = discriminant_value_fn(items, ctx.module) {
        let callee = ctx.alloc_expr(Expr::Path(Res::Function(function)), at);
        let bits = ctx.call(callee, [scrutinee], at);
        let ty = ctx.alloc_type(TypeRef::Path(Path {
            edition: None,
            bare_trait_object: None,
            anchor: PathAnchor::DefinitionCrate(crate::CrateId(0)),
            qself: None,
            segments: [Symbol::intern("primitive"), repr].into(),
            ranges: Box::default(),
            anchor_ranges: Box::default(),
            args: Box::default(),
        }));
        return ctx.alloc_expr(Expr::Cast { expr: bits, ty }, at);
    }
    let mut arms = Vec::new();
    for (v, variant) in s.variants.as_deref().unwrap_or_default().iter().enumerate() {
        let at = variant.def_range;
        let pat = match variant.kind {
            StructKind::Tuple => Pat::TupleStruct {
                strukt,
                variant: v as u32,
                pats: ctx.lists.alloc([]),
                rest: Some(0),
            },
            StructKind::Record => Pat::Record {
                strukt,
                variant: v as u32,
                fields: ctx.lists.alloc([]),
                rest: true,
            },
            StructKind::Unit => Pat::Unit(strukt, v as u32),
        };
        let pat = ctx.alloc_pat(pat, at);
        let body = discriminant(ctx, variant.discriminant, repr, at);
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
        });
    }
    ctx.match_(scrutinee, arms, at)
}

/// The body of `default` that `#[derive(Default)]` makes for `strukt`:
/// a struct of its fields' defaults (`S { a: Default::default(), .. }`,
/// each at its field, where rustc reports one without a default), or
/// an enum's `#[default]` variant.
fn derived_default_body(items: &ItemTree, function: FunctionId, strukt: StructId) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let value = match s.variants.as_deref() {
        Some(variants) => {
            let v = items.default_variants.get(&strukt).copied().unwrap_or(0);
            let at = variants.get(v as usize).map_or(whole, |v| v.def_range);
            build_variant(&mut ctx, strukt, v, Vec::new(), at)
        }
        None => {
            let default = lang_method(items, "Default", "default");
            let values: Vec<ExprId> = s
                .fields
                .iter()
                .map(|f| {
                    let at = f.def_range;
                    let callee = ctx.alloc_expr(Expr::Path(default), at);
                    ctx.source_map.segments.insert(callee, at);
                    ctx.call(callee, [], at)
                })
                .collect();
            ctx.record(strukt, 0, &s.fields, values, whole)
        }
    };
    let root = ctx.block([], Some(value), whole);
    ctx.finish(Vec::new(), root)
}

/// The body of `fmt` that `#[derive(Debug)]` makes for `strukt`, as
/// rustc's expansion writes it: `f.write_str("Unit")` for a unit
/// struct or variant, `f.debug_tuple("Name").field(&self.0).finish()`
/// for a tuple one and `f.debug_struct("Name").field("a",
/// &self.a).finish()` for one with named fields, each field's part at
/// the field, where rustc reports one that does not implement `Debug`;
/// for an enum, a `match` on the variant `self` holds.
fn derived_debug_body(items: &ItemTree, function: FunctionId, strukt: StructId) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let (params, bindings) = ctx.receivers(data, "f");
    let formatter = bindings[1];
    // `receiver.method(args)`, at `at`.
    let method =
        |ctx: &mut Ctx<'_>, receiver: ExprId, name: &str, args: Vec<ExprId>, at: TextRange| {
            let call = alloc_expr!(
                ctx,
                Expr::MethodCall {
                    receiver,
                    method: Symbol::intern(name),
                    args: ctx.lists.alloc(args),
                },
                at,
            );
            ctx.source_map.expr_fields.insert(call, [at]);
            call
        };
    let string = |ctx: &mut Ctx<'_>, text: &str, at: TextRange| {
        ctx.alloc_expr(Expr::Literal(Literal::Str(text.into())), at)
    };
    // What one struct or variant with fields `fields` writes, each
    // field's value given by `value`.
    let write = |ctx: &mut Ctx<'_>,
                 name: Symbol,
                 kind: StructKind,
                 fields: &[crate::item_tree::Field],
                 at: TextRange,
                 value: &mut dyn FnMut(&mut Ctx<'_>, usize, TextRange) -> ExprId| {
        let f = ctx.local(formatter, at);
        let name_expr = string(ctx, name.as_str(), at);
        if kind == StructKind::Unit || (fields.is_empty() && kind != StructKind::Record) {
            return method(ctx, f, "write_str", vec![name_expr], at);
        }
        let record = kind == StructKind::Record;
        let builder = if record {
            "debug_struct"
        } else {
            "debug_tuple"
        };
        let mut chain = method(ctx, f, builder, vec![name_expr], at);
        for (i, field) in fields.iter().enumerate() {
            let fat = field.def_range;
            let v = value(ctx, i, fat);
            let mut args = Vec::new();
            if record {
                args.push(string(ctx, field.name.as_str(), fat));
            }
            args.push(v);
            chain = method(ctx, chain, "field", args, fat);
        }
        method(ctx, chain, "finish", Vec::new(), at)
    };
    let value = match s.variants.as_deref() {
        None => {
            let this = bindings[0];
            let mut field_value = |ctx: &mut Ctx<'_>, i: usize, at: TextRange| {
                let field = &s.fields[i];
                let place = ctx.field_of(this, field, s.repr_pack.is_some());
                let reference = ctx.borrow(place, at);
                if i + 1 < s.fields.len() {
                    return reference;
                }
                // An unsized last field is passed as `&&self.x`, as rustc
                // passes every last field: a `&&T` coerces to `&dyn Debug`
                // where a `&T` cannot.
                ctx.borrow(reference, at)
            };
            write(&mut ctx, s.name, s.kind, &s.fields, whole, &mut field_value)
        }
        Some(variants) => {
            let mut arms = Vec::new();
            for (v, variant) in variants.iter().enumerate() {
                let (pat, mine) = variant_pat(&mut ctx, strukt, v as u32, "__self_");
                let mut field_value =
                    |ctx: &mut Ctx<'_>, i: usize, at: TextRange| ctx.local(mine[i], at);
                let body = write(
                    &mut ctx,
                    variant.name,
                    variant.kind,
                    &variant.fields,
                    variant.def_range,
                    &mut field_value,
                );
                arms.push(MatchArm {
                    pat,
                    guard: None,
                    body,
                });
            }
            ctx.match_self(bindings[0], arms, whole)
        }
    };
    let root = ctx.block([], Some(value), whole);
    ctx.finish(params, root)
}

/// The body of `hash` that `#[derive(Hash)]` makes for `strukt`, as
/// rustc expands it: for an enum of more than one variant, `Hash::hash`
/// of its discriminant (of its `repr` type, `isize` by default), then of
/// each field of the struct or of the variant `self` holds, in order,
/// each at its field, where rustc reports one that does not implement
/// `Hash`.
fn derived_hash_body(items: &ItemTree, function: FunctionId, strukt: StructId) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let (params, bindings) = ctx.receivers(data, "state");
    let hash = lang_method(items, "Hash", "hash");
    let state = bindings[1];
    // `Hash::hash(value, state);`
    let call = |ctx: &mut Ctx<'_>, value: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(hash), at);
        ctx.source_map.segments.insert(callee, at);
        let f = ctx.local(state, at);
        let expr = ctx.call(callee, [value, f], at);
        Stmt::Expr {
            expr,
            has_semicolon: true,
        }
    };
    let mut stmts = Vec::new();
    match s.variants.as_deref() {
        None => {
            for field in s.fields.iter() {
                let at = field.def_range;
                let place = ctx.field_of(bindings[0], field, s.repr_pack.is_some());
                let value = ctx.borrow(place, at);
                stmts.push(call(&mut ctx, value, at));
            }
        }
        Some(variants) => {
            if variants.len() > 1 {
                // `let __self_discr = discriminant_value(self) as isize;
                // Hash::hash(&__self_discr, state);`
                let init = derived_discriminant(&mut ctx, strukt, bindings[0], whole);
                let binding = ctx.let_(&mut stmts, "__self_discr", init, whole);
                let discr = ctx.local(binding, whole);
                let value = ctx.borrow(discr, whole);
                stmts.push(call(&mut ctx, value, whole));
            }
            let mut arms = Vec::new();
            for (v, variant) in variants.iter().enumerate() {
                let (pat, mine) = variant_pat(&mut ctx, strukt, v as u32, "__self_");
                let calls: Vec<Stmt> = variant
                    .fields
                    .iter()
                    .zip(&mine)
                    .map(|(field, &b)| {
                        let at = field.def_range;
                        let value = ctx.local(b, at);
                        call(&mut ctx, value, at)
                    })
                    .collect();
                let body = ctx.block(calls, None, variant.def_range);
                arms.push(MatchArm {
                    pat,
                    guard: None,
                    body,
                });
            }
            let matched = ctx.match_self(bindings[0], arms, whole);
            stmts.push(Stmt::Expr {
                expr: matched,
                has_semicolon: true,
            });
        }
    }
    let root = ctx.block(stmts, None, whole);
    ctx.finish(params, root)
}

/// The body of `eq` that `#[derive(PartialEq)]` makes for an enum of more
/// than one variant, as rustc expands it: the discriminants compared
/// first, then the fields of the variants that have any.
///
/// ```text
/// let __self_discr = discriminant_value(self);
/// let __arg1_discr = discriminant_value(other);
/// __self_discr == __arg1_discr
///     && match self { E::A(a) => match other { E::A(b) => *a == *b, _ => true }, _ => true }
/// ```
fn derived_enum_eq_body(
    items: &ItemTree,
    function: FunctionId,
    strukt: StructId,
    discriminant: FunctionId,
) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let variants = s.variants.as_deref().unwrap_or_default();
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let (params, receivers) = ctx.receivers(data, "other");
    let truth =
        |ctx: &mut Ctx<'_>, at: TextRange| ctx.alloc_expr(Expr::Literal(Literal::Bool(true)), at);
    let mut stmts = Vec::new();
    let mut discriminants = Vec::new();
    for (&receiver, name) in receivers.iter().zip(["__self_discr", "__arg1_discr"]) {
        let callee = ctx.alloc_expr(Expr::Path(Res::Function(discriminant)), whole);
        let arg = ctx.local(receiver, whole);
        let init = ctx.call(callee, [arg], whole);
        let binding = ctx.let_(&mut stmts, name, init, whole);
        discriminants.push(ctx.local(binding, whole));
    }
    let same = ctx.binary(
        BinaryOp::Cmp(CmpOp::Eq),
        discriminants[0],
        discriminants[1],
        whole,
    );
    let mut arms = Vec::new();
    for (v, variant) in variants.iter().enumerate() {
        if variant.fields.is_empty() {
            continue;
        }
        let at = variant.def_range;
        let (pat, mine) = variant_pat(&mut ctx, strukt, v as u32, "__self_");
        let (other_pat, theirs) = variant_pat(&mut ctx, strukt, v as u32, "__arg1_");
        let mut all: Option<ExprId> = None;
        for ((f, &a), &b) in variant.fields.iter().zip(&mine).zip(&theirs) {
            let at = f.def_range;
            let [lhs, rhs] = [a, b].map(|binding| {
                let operand = ctx.local(binding, at);
                ctx.deref(operand, at)
            });
            all = Some(ctx.and_equal(all, lhs, rhs, at));
        }
        let equal = all.expect("a variant with fields");
        // Another variant is not there: the discriminants are the same.
        let wild = ctx.alloc_pat(Pat::Wild, at);
        let unreached = truth(&mut ctx, at);
        let other = ctx.local(receivers[1], at);
        let inner = [
            MatchArm {
                pat: other_pat,
                guard: None,
                body: equal,
            },
            MatchArm {
                pat: wild,
                guard: None,
                body: unreached,
            },
        ];
        let body = ctx.match_(other, inner, at);
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
        });
    }
    let tail = if arms.is_empty() {
        same
    } else {
        // The variants without fields are equal once their discriminants are.
        let wild = ctx.alloc_pat(Pat::Wild, whole);
        let body = truth(&mut ctx, whole);
        arms.push(MatchArm {
            pat: wild,
            guard: None,
            body,
        });
        let scrutinee = ctx.local(receivers[0], whole);
        let fields = ctx.match_(scrutinee, arms, whole);
        ctx.binary(BinaryOp::Logic(LogicOp::And), same, fields, whole)
    };
    let root = ctx.block(stmts, Some(tail), whole);
    ctx.finish(params, root)
}

/// The body of the method `#[derive]` makes for enum `strukt`: a `match`
/// on its variants, with a binding for each field. `Clone` builds the
/// variant from the fields' clones, `PartialEq` compares the fields of
/// the same variants (`E::A(a) => match other { E::A(b) => *a == *b, _
/// => false }`),
/// `Eq` checks each field's type, and `Clone` for an enum that derives
/// `Copy` too checks its fields are `Clone`, then copies.
fn derived_enum_body(
    items: &ItemTree,
    function: FunctionId,
    strukt: StructId,
    derive: Derive,
) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let variants = s.variants.as_deref().unwrap_or_default();
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let (params, receivers) = ctx.receivers(data, "other");
    // `Tr::method(arg)`, for the lang trait `lang` or the function at
    // `path` in `core`.
    let call = |ctx: &mut Ctx<'_>, callee: Res, arg: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(callee), at);
        ctx.source_map.segments.insert(callee, at);
        ctx.call(callee, [arg], at)
    };

    let assert_clone = assert_param_is_clone(items, data.loc.module);
    let copies = derive == Derive::Copy;
    let mut arms = Vec::new();
    for (v, variant) in variants.iter().enumerate() {
        let v = v as u32;
        let (pat, mine) = variant_pat(&mut ctx, strukt, v, "__self_");
        let body = match derive {
            Derive::Clone => {
                let values: Vec<ExprId> = variant
                    .fields
                    .iter()
                    .zip(&mine)
                    .map(|(f, &b)| {
                        let arg = ctx.local(b, f.def_range);
                        call(
                            &mut ctx,
                            lang_method(items, "clone", "clone"),
                            arg,
                            f.def_range,
                        )
                    })
                    .collect();
                build_variant(&mut ctx, strukt, v, values, variant.def_range)
            }
            Derive::PartialEq => {
                let (other_pat, theirs) = variant_pat(&mut ctx, strukt, v, "__other_");
                let mut all: Option<ExprId> = None;
                for ((f, &a), &b) in variant.fields.iter().zip(&mine).zip(&theirs) {
                    let at = f.def_range;
                    let deref = |ctx: &mut Ctx<'_>, binding| {
                        let operand = ctx.local(binding, at);
                        ctx.deref(operand, at)
                    };
                    let (lhs, rhs) = (deref(&mut ctx, a), deref(&mut ctx, b));
                    all = Some(ctx.and_equal(all, lhs, rhs, at));
                }
                let at = variant.def_range;
                let equal =
                    all.unwrap_or_else(|| ctx.alloc_expr(Expr::Literal(Literal::Bool(true)), at));
                // Another variant is unequal.
                let wild = ctx.alloc_pat(Pat::Wild, at);
                let unequal = ctx.alloc_expr(Expr::Literal(Literal::Bool(false)), at);
                let other = ctx.local(receivers[1], at);
                let arms = [
                    MatchArm {
                        pat: other_pat,
                        guard: None,
                        body: equal,
                    },
                    MatchArm {
                        pat: wild,
                        guard: None,
                        body: unequal,
                    },
                ];
                ctx.match_(other, arms, at)
            }
            Derive::PartialOrd | Derive::Ord => unreachable!("made by `derived_ord_body`"),
            Derive::Default => unreachable!("made by `derived_default_body`"),
            Derive::Debug => unreachable!("made by `derived_debug_body`"),
            Derive::Hash => unreachable!("made by `derived_hash_body`"),
            Derive::Eq | Derive::Copy => {
                let check = if copies {
                    assert_clone
                } else {
                    lang_method(items, "total_eq", "assert_receiver_is_total_eq")
                };
                let stmts: Vec<Stmt> = variant
                    .fields
                    .iter()
                    .zip(&mine)
                    .map(|(f, &b)| {
                        let arg = ctx.local(b, f.def_range);
                        Stmt::Expr {
                            expr: call(&mut ctx, check, arg, f.def_range),
                            has_semicolon: true,
                        }
                    })
                    .collect();
                ctx.block(stmts, None, variant.def_range)
            }
        };
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
        });
    }
    let matched = ctx.match_self(receivers[0], arms, whole);
    let root = if copies {
        // `{ match self { .. }; *self }`
        let this = ctx.local(receivers[0], whole);
        let copy = ctx.deref(this, whole);
        alloc_expr!(
            ctx,
            Expr::Block {
                stmts: ctx.lists.alloc([Stmt::Expr {
                    expr: matched,
                    has_semicolon: true,
                }]),
                tail: Some(copy),
                is_unsafe: false,
            },
            whole,
        )
    } else {
        ctx.block([], Some(matched), whole)
    };
    ctx.finish(params, root)
}

/// The body of the `partial_cmp` or `cmp` that `#[derive(PartialOrd)]` or
/// `#[derive(Ord)]` makes for `strukt`, as rustc expands them: a struct's
/// fields compared in order, the first unequal one deciding
/// (`match PartialOrd::partial_cmp(&self.a, &other.a) { Some(Equal) =>
/// .., cmp => cmp }`); an enum's discriminants, unless both are the same
/// variant, whose fields are compared the same way. Each field's
/// comparison is at the field, where rustc reports one that does not
/// implement the trait.
fn derived_ord_body(
    items: &ItemTree,
    function: FunctionId,
    strukt: StructId,
    derive: Derive,
) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let whole = s.name_range;
    let (params, receivers) = ctx.receivers(data, "other");
    let partial = derive == Derive::PartialOrd;
    let (lang, method) = if partial {
        ("partial_ord", "partial_cmp")
    } else {
        ("Ord", "cmp")
    };
    let compare = lang_method(items, lang, method);
    let variant_of = |lang: &str, name: &str| {
        let strukt = *items.lang_enums.get(&Symbol::intern(lang))?;
        Some((
            strukt,
            items.structs[strukt].variant_named(Symbol::intern(name))?,
        ))
    };
    let (some, equal) = (
        variant_of("Option", "Some"),
        variant_of("Ordering", "Equal"),
    );
    // `PartialOrd::partial_cmp(a, b)`
    let call = |ctx: &mut Ctx<'_>, a: ExprId, b: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(compare), at);
        ctx.source_map.segments.insert(callee, at);
        ctx.call(callee, [a, b], at)
    };
    // `Some(Equal)` or `Equal`, as a pattern or a value.
    let equal_pat = |ctx: &mut Ctx<'_>, at: TextRange| {
        let Some((ordering, v)) = equal else {
            return ctx.alloc_pat(Pat::Missing, at);
        };
        let inner = ctx.alloc_pat(Pat::Unit(ordering, v), at);
        match some {
            Some((option, some)) if partial => alloc_pat!(
                ctx,
                Pat::TupleStruct {
                    strukt: option,
                    variant: some,
                    pats: ctx.lists.alloc([inner]),
                    rest: None,
                },
                at,
            ),
            _ => inner,
        }
    };
    let equal_value = |ctx: &mut Ctx<'_>, at: TextRange| {
        let Some((ordering, v)) = equal else {
            return ctx.alloc_expr(Expr::Missing, at);
        };
        let inner = ctx.alloc_expr(Expr::Path(Res::Variant(ordering, v)), at);
        match some {
            Some((option, some)) if partial => {
                let callee = ctx.alloc_expr(Expr::Path(Res::Variant(option, some)), at);
                ctx.call(callee, [inner], at)
            }
            _ => inner,
        }
    };
    // The comparisons of fields, the first unequal one deciding.
    let chain = |ctx: &mut Ctx<'_>, comparisons: Vec<(ExprId, TextRange)>, at: TextRange| {
        let Some(&(last, _)) = comparisons.last() else {
            return equal_value(ctx, at);
        };
        let mut result = last;
        for &(comparison, at) in comparisons.iter().rev().skip(1) {
            let same = equal_pat(ctx, at);
            let binding = ctx.bindings.alloc(Binding {
                name: Symbol::intern("cmp"),
                mutable: false,
                by_ref: None,
            });
            let unequal = ctx.alloc_pat(Pat::Bind { binding, sub: None }, at);
            let decided = ctx.local(binding, at);
            let arms = [
                MatchArm {
                    pat: same,
                    guard: None,
                    body: result,
                },
                MatchArm {
                    pat: unequal,
                    guard: None,
                    body: decided,
                },
            ];
            result = ctx.match_(comparison, arms, at);
        }
        result
    };
    let (stmts, tail) = match s.variants.as_deref() {
        None => {
            let mut comparisons = Vec::new();
            for f in s.fields.iter() {
                let at = f.def_range;
                let [a, b] = [receivers[0], receivers[1]].map(|binding| {
                    let place = ctx.field_of(binding, f, s.repr_pack.is_some());
                    ctx.borrow(place, at)
                });
                comparisons.push((call(&mut ctx, a, b, at), at));
            }
            (Vec::new(), chain(&mut ctx, comparisons, whole))
        }
        Some([]) => (Vec::new(), ctx.match_self(receivers[0], Vec::new(), whole)),
        Some(variants) => {
            // `let __self_discr = discriminant_value(self) as isize;`,
            // unless there is one variant.
            let single = variants.len() == 1;
            let names: &[&str] = if single {
                &[]
            } else {
                &["__self_discr", "__arg1_discr"]
            };
            let mut stmts = Vec::new();
            let mut discriminants = Vec::new();
            for (receiver, name) in receivers.iter().zip(names) {
                let init = derived_discriminant(&mut ctx, strukt, *receiver, whole);
                let binding = ctx.let_(&mut stmts, name, init, whole);
                discriminants.push(binding);
            }
            let by_discriminant = |ctx: &mut Ctx<'_>, at: TextRange| {
                let [a, b] = [discriminants[0], discriminants[1]].map(|binding| {
                    let value = ctx.local(binding, at);
                    ctx.borrow(value, at)
                });
                call(ctx, a, b, at)
            };
            let mut arms = Vec::new();
            for (v, variant) in variants.iter().enumerate() {
                if variant.fields.is_empty() {
                    continue;
                }
                let at = variant.def_range;
                let (pat, mine) = variant_pat(&mut ctx, strukt, v as u32, "__self_");
                let (other_pat, theirs) = variant_pat(&mut ctx, strukt, v as u32, "__arg1_");
                let comparisons = variant
                    .fields
                    .iter()
                    .zip(mine.iter().zip(&theirs))
                    .map(|(f, (&a, &b))| {
                        let at = f.def_range;
                        let (a, b) = (ctx.local(a, at), ctx.local(b, at));
                        (call(&mut ctx, a, b, at), at)
                    })
                    .collect();
                let same = chain(&mut ctx, comparisons, at);
                let mut inner = vec![MatchArm {
                    pat: other_pat,
                    guard: None,
                    body: same,
                }];
                if !single {
                    let wild = ctx.alloc_pat(Pat::Wild, at);
                    let different = by_discriminant(&mut ctx, at);
                    inner.push(MatchArm {
                        pat: wild,
                        guard: None,
                        body: different,
                    });
                }
                let other = ctx.local(receivers[1], at);
                let body = ctx.match_(other, inner, at);
                arms.push(MatchArm {
                    pat,
                    guard: None,
                    body,
                });
            }
            let tail = if arms.is_empty() && single {
                equal_value(&mut ctx, whole)
            } else if arms.is_empty() {
                by_discriminant(&mut ctx, whole)
            } else {
                if arms.len() < variants.len() {
                    let wild = ctx.alloc_pat(Pat::Wild, whole);
                    let body = by_discriminant(&mut ctx, whole);
                    arms.push(MatchArm {
                        pat: wild,
                        guard: None,
                        body,
                    });
                }
                let scrutinee = ctx.local(receivers[0], whole);
                ctx.match_(scrutinee, arms, whole)
            };
            (stmts, tail)
        }
    };
    let root = ctx.block(stmts, Some(tail), whole);
    ctx.finish(params, root)
}

/// A variant's discriminant as a value of the enum's `repr` type: a
/// literal (`-1isize`), or its constant plus the variants since.
fn discriminant(
    ctx: &mut Ctx<'_>,
    value: crate::Discriminant,
    repr: Symbol,
    at: TextRange,
) -> ExprId {
    let literal = |ctx: &mut Ctx<'_>, value: i128| {
        let int = Literal::Int {
            value: value.unsigned_abs(),
            suffix: Some(repr),
        };
        let int = ctx.alloc_expr(Expr::Literal(int), at);
        if value >= 0 {
            return int;
        }
        ctx.alloc_expr(
            Expr::Unary {
                op: ast::UnaryOp::Neg,
                operand: int,
            },
            at,
        )
    };
    match value {
        crate::Discriminant::Value(value) => literal(ctx, value),
        crate::Discriminant::Const { konst, offset } => {
            let base = ctx.alloc_expr(Expr::Path(Res::Const(konst)), at);
            if offset == 0 {
                return base;
            }
            let offset = literal(ctx, offset.into());
            let sum = ctx.alloc_expr(
                Expr::Binary {
                    op: BinaryOp::Arith(ast::ArithOp::Add),
                    lhs: base,
                    rhs: offset,
                },
                at,
            );
            ctx.source_map.ops.insert(sum, at);
            sum
        }
    }
}

/// A pattern matching variant `v` of enum `strukt`, binding each field
/// to a name made from `prefix`, and the bindings, in field order.
fn variant_pat(
    ctx: &mut Ctx<'_>,
    strukt: StructId,
    v: u32,
    prefix: &str,
) -> (PatId, Vec<BindingId>) {
    let variant = &ctx.items.structs[strukt]
        .variants
        .as_deref()
        .unwrap_or_default()[v as usize];
    let mut bindings = Vec::new();
    let mut pats = Vec::new();
    for (i, f) in variant.fields.iter().enumerate() {
        let binding = ctx.bindings.alloc(Binding {
            name: Symbol::intern(&format!("{prefix}{i}")),
            mutable: false,
            by_ref: None,
        });
        bindings.push(binding);
        pats.push((
            f.name,
            ctx.alloc_pat(Pat::Bind { binding, sub: None }, f.def_range),
        ));
    }
    let at = variant.def_range;
    let pat = match variant.kind {
        StructKind::Tuple => Pat::TupleStruct {
            strukt,
            variant: v,
            pats: ctx.lists.alloc(pats.into_iter().map(|(_, p)| p)),
            rest: None,
        },
        StructKind::Record => Pat::Record {
            strukt,
            variant: v,
            fields: ctx.lists.alloc(pats),
            rest: false,
        },
        StructKind::Unit => Pat::Unit(strukt, v),
    };
    (ctx.alloc_pat(pat, at), bindings)
}

/// Variant `v` of enum `strukt` built from `values`, one per field.
fn build_variant(
    ctx: &mut Ctx<'_>,
    strukt: StructId,
    v: u32,
    values: Vec<ExprId>,
    at: TextRange,
) -> ExprId {
    let variant = &ctx.items.structs[strukt]
        .variants
        .as_deref()
        .unwrap_or_default()[v as usize];
    match variant.kind {
        StructKind::Unit => ctx.alloc_expr(Expr::Path(Res::Variant(strukt, v)), at),
        StructKind::Tuple => {
            let callee = ctx.alloc_expr(Expr::Path(Res::Variant(strukt, v)), at);
            ctx.call(callee, values, at)
        }
        StructKind::Record => ctx.record(strukt, v, &variant.fields, values, at),
    }
}
