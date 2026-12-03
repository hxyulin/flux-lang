//! Lowers a function body from the typed AST to HIR.

use std::borrow::Cow;
use std::sync::Arc;

use flux_arena::{Arena, SliceId};
use flux_intern::{Symbol, kw, sym};
use flux_syntax::ast::{self, AstNode, BinaryOp, CmpOp, LiteralKind, LogicOp};
use flux_syntax::parser::Fragment;
use flux_syntax::{Parse, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxTree, TextRange};
use rustc_hash::FxHashMap;

use flux_arena::ArenaMap;

use crate::body::TypeRefId;
use crate::body::{
    Binding, BindingId, Body, BodyLists, BodySourceMap, Expr, ExprId, Literal, LoopSource,
    MatchArm, Pat, PatId, PathGenerics, RecordTarget, Res, SegmentArgs, Stmt,
    VariantPatternFields,
};
use crate::def_map::{Def, Ns, ResolveError, Resolved};
use crate::item_tree::{GenericArgs, PathAnchor, lower_generic_args, lower_generic_path};
use crate::item_tree::{
    ImplTraitSite, check_attr, check_attrs, expand_types, lower_type, reject_impl_trait,
    unsupported, with_macro_types,
};
use crate::literal::{
    parse_float, parse_int, unescape_byte, unescape_byte_str, unescape_c_str, unescape_char,
    unescape_str,
};
use crate::macros::{self, CallSite, MacroDef, MacroScopeId};
use crate::{
    Bound, ConstId, Derive, Diagnostic, FileId, FunctionId, ImplTarget, ItemTree, ModuleId, Owner,
    Path, StructId, StructKind, TypeRef,
};

mod scopes;
// Evaluate pooled children before borrowing the entire context for node allocation.
macro_rules! alloc_expr {
    ($ctx:ident, $expr:expr, $range:expr $(,)?) => {{
        let expr = $expr;
        $ctx.alloc_expr(expr, $range)
    }};
}
macro_rules! alloc_pat {
    ($ctx:ident, $pat:expr, $range:expr $(,)?) => {{
        let pat = $pat;
        $ctx.alloc_pat(pat, $range)
    }};
}
use scopes::{Ident, Scopes};

/// Where a pattern binds, for "cannot shadow" messages.
#[derive(Clone, Copy)]
enum PatSite {
    Let,
    Param,
    Match,
}

enum PatternVariant {
    Nominal(StructId, u32),
    Projected(TypeRefId, Symbol),
}

/// A lowered body with its source map and diagnostics.
#[derive(Debug)]
pub struct LoweredBody {
    pub body: Body,
    pub source_map: BodySourceMap,
    pub diagnostics: Vec<Diagnostic>,
}

/// Lowers the value of constant `konst`, which must have one: a body
/// without parameters.
pub fn lower_const<'a>(tree: &'a SyntaxTree, items: &'a ItemTree, konst: ConstId) -> LoweredBody {
    let data = &items.consts[konst];
    let _file = crate::item_tree::TypesFile::enter(data.loc.file);
    if let Some((strukt, _)) = data.discriminant {
        // An enum's discriminant, in the enum's scope: `Self` is the
        // enum, which is not generic (reported otherwise).
        let v = ast::Variant::cast(tree.node(data.node)).expect("discriminants point at variants");
        let mut ctx = Ctx::new(items, data.loc.module, None, None);
        ctx.macro_scope = data.macro_scope;
        ctx.place = Some(Place {
            tree,
            file: data.loc.file,
            function: None,
            item_start: data.item_range.start(),
        });
        ctx.in_impl = true;
        ctx.self_target = Some(ImplTarget::Struct(strukt));
        let root = ctx.lower_opt(v.expr(), v.syntax());
        return ctx.finish(Vec::new(), root);
    }
    let node = tree.node(data.node);
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, None);
    ctx.macro_scope = data.macro_scope;
    ctx.place = Some(Place {
        tree,
        file: data.loc.file,
        function: None,
        item_start: data.item_range.start(),
    });
    if let Some(anon) = data.anon {
        // An array length or the like, whose node is the expression.
        ctx.anon_in = anon.function;
        if let Some(strukt) = anon.self_adt {
            ctx.in_impl = true;
            ctx.self_target = Some(ImplTarget::Struct(strukt));
        }
        let root = ctx.lower_opt(ast::Expr::cast(node), node);
        return ctx.finish(Vec::new(), root);
    }
    let body = match ast::Static::cast(node) {
        Some(st) => st.body(),
        None => ast::Const::cast(node)
            .expect("constants point at CONST nodes")
            .body(),
    };
    let root = ctx.lower_opt(body, node);
    ctx.finish(Vec::new(), root)
}

/// Lowers the body of `function`, which must have one.
pub fn lower_body<'a>(
    tree: &'a SyntaxTree,
    items: &'a ItemTree,
    function: FunctionId,
) -> LoweredBody {
    let data = &items.functions[function];
    if let Some((strukt, derive)) = data.derived {
        return derived_body(items, function, strukt, derive);
    }
    let _file = crate::item_tree::TypesFile::enter(data.loc.file);
    if let Some((strukt, variant)) = data.ctor {
        return ctor_body(items, function, strukt, variant);
    }
    let node = tree.node(data.node);
    let f = ast::Fn::cast(node).expect("functions point at FN nodes");
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    ctx.macro_scope = data.macro_scope;
    ctx.place = Some(Place {
        tree,
        file: data.loc.file,
        function: Some(function),
        item_start: data.item_range.start(),
    });
    let mut params = Vec::new();
    let mut variadic = None;
    if let Some(list) = f.param_list() {
        if let Some(param) = list.self_param().filter(|_| data.has_self) {
            let binding = ctx.bindings.alloc(Binding {
                name: kw::SelfLower,
                mutable: param.amp_token().is_none() && param.mut_token().is_some(),
                by_ref: None,
            });
            // A macro may supply `self` separately from the reference tokens.
            let ctxt = param
                .self_token()
                .map_or(param.syntax().ctxt(), |token| token.ctxt());
            let self_name = Ident::new(kw::SelfLower, ctxt);
            ctx.scopes.push((self_name, binding));
            let range = param.syntax().text_range();
            params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, range));
        }
        for param in list.params() {
            // Signature collection already reported malformed cfg attributes.
            if !crate::item_tree::item_enabled(param.syntax(), &mut Vec::new()) {
                continue;
            }
            if param.dot3_token().is_some() {
                if data.is_variadic {
                    variadic = Some(param);
                }
                continue;
            }
            if let Some(pat @ ast::Pat::OrPat(_)) = param.pat() {
                ctx.error(
                    pat.syntax().text_range(),
                    "function parameters require top-level or-patterns in parentheses",
                );
            }
            params.push(ctx.lower_top_pat(param.pat(), param.syntax(), PatSite::Param));
        }
        // Each name may be bound by one parameter only. Most parameters
        // are names, compared without allocating.
        let name = |ctx: &Ctx<'_>, p: PatId| match ctx.pats[p] {
            Pat::Bind { binding, sub: None } => Some(ctx.bindings[binding].name),
            _ => None,
        };
        let simple = params.iter().all(|&p| {
            matches!(
                ctx.pats[p],
                Pat::Bind { sub: None, .. } | Pat::Wild | Pat::Missing
            )
        });
        if simple {
            for i in 1..params.len() {
                let Some(n) = name(&ctx, params[i]) else {
                    continue;
                };
                if params[..i].iter().any(|&q| name(&ctx, q) == Some(n)) {
                    let range = ctx.source_map.pats.get(params[i]).copied();
                    ctx.error(
                        range.unwrap_or_default(),
                        format!("identifier `{n}` is bound more than once in this parameter list"),
                    );
                }
            }
        } else if params.len() > 1 {
            let mut binds = Vec::new();
            let mut stack: Vec<PatId> = params.iter().rev().copied().collect();
            while let Some(p) = stack.pop() {
                if let Pat::Bind { binding, .. } = ctx.pats[p] {
                    binds.push((ctx.bindings[binding].name, p));
                }
                let first = stack.len();
                stack.extend(ctx.pats[p].children(&ctx.lists));
                stack[first..].reverse();
            }
            for i in 1..binds.len() {
                let (name, p) = binds[i];
                if binds[..i].iter().any(|&(n, _)| n == name) {
                    let range = ctx.source_map.pats.get(p).copied().unwrap_or_default();
                    ctx.error(
                        range,
                        format!(
                            "identifier `{name}` is bound more than once in this parameter list"
                        ),
                    );
                }
            }
        }
    }
    let root = match f.body() {
        Some(block) => {
            if data.is_async {
                ctx.lower_async_function(block, &mut params)
            } else if let Some(param) = variadic {
                ctx.lower_variadic_function(block, param)
            } else {
                ctx.lower_block(block)
            }
        }
        None => ctx.alloc_expr(Expr::Missing, f.syntax().text_range()),
    };
    if data.is_naked {
        for &param in &params {
            let allowed = match ctx.pats[param] {
                Pat::Wild | Pat::Missing => true,
                Pat::Bind { binding, sub: None } => {
                    let b = &ctx.bindings[binding];
                    !b.mutable && b.by_ref.is_none()
                }
                _ => false,
            };
            if !allowed {
                ctx.error(
                    ctx.source_map.pats.get(param).copied().unwrap_or(data.sig_range),
                    "patterns not allowed in naked function parameters",
                );
            }
        }
        let mut sole = root;
        while let Expr::Block { stmts, tail, .. } = ctx.exprs[sole] {
            sole = match (&ctx.lists[stmts], tail) {
                ([], Some(expr)) => expr,
                ([Stmt::Expr { expr, .. }], None) => *expr,
                _ => break,
            };
        }
        if !matches!(&ctx.exprs[sole], Expr::InlineAsm(asm) if asm.options.naked)
            && !matches!(ctx.exprs[sole], Expr::Missing)
        {
            ctx.error(
                f.body().map_or(data.item_range, |body| body.syntax().text_range()),
                "naked function bodies must contain a single `naked_asm!` invocation",
            );
        }
    }
    ctx.finish(params, root)
}

/// Rust's packed derives copy each field into aligned temporary storage.
fn derived_field_value(ctx: &mut Ctx<'_>, packed: bool, place: ExprId, at: TextRange) -> ExprId {
    if packed {
        let stmts = ctx.lists.alloc([]);
        ctx.alloc_expr(
            Expr::Block {
                stmts,
                tail: Some(place),
                is_unsafe: false,
            },
            at,
        )
    } else {
        place
    }
}

/// The body of the method `#[derive]` makes for `strukt`, from its
/// fields: `S { a: Clone::clone(&self.a), .. }` for `Clone`,
/// `self.a == other.a && ..` for `PartialEq`, and a call of
/// `Eq::assert_receiver_is_total_eq(&self.a)` per field for `Eq`. Each
/// field's part is at the field, where rustc reports one that does not
/// implement the trait.
fn derived_body(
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
    let mut params = Vec::new();
    let mut bindings = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("other")]
        .into_iter()
        .take(data.params.len())
    {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        bindings.push(binding);
    }
    // `binding.field`, at the field.
    let field_of = |ctx: &mut Ctx<'_>, binding: BindingId, field: &crate::Field| {
        let at = field.def_range;
        let base = ctx.alloc_expr(Expr::Path(Res::Local(binding)), at);
        let place = ctx.alloc_expr(
            Expr::Field {
                expr: base,
                name: field.name,
            },
            at,
        );
        ctx.source_map.expr_fields.insert(place, [field.name_range]);
        derived_field_value(ctx, s.repr_pack.is_some(), place, at)
    };
    // `Tr::method(&self.field)`, for the lang trait `lang`.
    let call = |ctx: &mut Ctx<'_>, lang: &str, method: &str, field: &crate::Field| {
        let at = field.def_range;
        let place = field_of(ctx, bindings[0], field);
        let arg = ctx.alloc_expr(
            Expr::Ref {
                mutable: false,
                expr: place,
            },
            at,
        );
        let res = match items.lang_traits.get(&Symbol::intern(lang)) {
            Some(&t) => Res::Assoc {
                ty: None,
                trait_: Some(t),
                name: Symbol::intern(method),
            },
            None => Res::Err,
        };
        let callee = ctx.alloc_expr(Expr::Path(res), at);
        ctx.source_map.segments.insert(callee, at);
        alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([arg]),
            },
            at,
        )
    };
    let whole = s.name_range;
    let (stmts, tail) = match derive {
        Derive::Clone => {
            let fields: Vec<(Symbol, ExprId)> = s
                .fields
                .iter()
                .map(|f| (f.name, call(&mut ctx, "clone", "clone", f)))
                .collect();
            let record = alloc_expr!(
                ctx,
                Expr::Record {
                    target: RecordTarget::Nominal(strukt, 0),
                    fields: ctx.lists.alloc(fields),
                    spread: None,
                },
                whole,
            );
            let names: Vec<TextRange> = s.fields.iter().map(|f| f.name_range).collect();
            ctx.source_map.expr_fields.insert(record, names);
            ctx.source_map.paths.insert(record, whole);
            (Vec::new(), Some(record))
        }
        Derive::PartialEq => {
            let mut all: Option<ExprId> = None;
            for f in s.fields.iter() {
                let lhs = field_of(&mut ctx, bindings[0], f);
                let rhs = field_of(&mut ctx, bindings[1], f);
                let eq = ctx.alloc_expr(
                    Expr::Binary {
                        op: BinaryOp::Cmp(CmpOp::Eq),
                        lhs,
                        rhs,
                    },
                    f.def_range,
                );
                ctx.source_map.ops.insert(eq, f.def_range);
                all = Some(match all {
                    None => eq,
                    Some(prev) => {
                        let and = ctx.alloc_expr(
                            Expr::Binary {
                                op: BinaryOp::Logic(LogicOp::And),
                                lhs: prev,
                                rhs: eq,
                            },
                            f.def_range,
                        );
                        ctx.source_map.ops.insert(and, f.def_range);
                        and
                    }
                });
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
                let place = field_of(&mut ctx, bindings[0], f);
                let arg = ctx.alloc_expr(
                    Expr::Ref {
                        mutable: false,
                        expr: place,
                    },
                    at,
                );
                let callee = ctx.alloc_expr(Expr::Path(res), at);
                let call = alloc_expr!(
                    ctx,
                    Expr::Call {
                        callee,
                        args: ctx.lists.alloc([arg]),
                    },
                    at,
                );
                stmts.push(Stmt::Expr {
                    expr: call,
                    has_semicolon: true,
                });
            }
            let this = ctx.alloc_expr(Expr::Path(Res::Local(bindings[0])), whole);
            let copy = ctx.alloc_expr(
                Expr::Unary {
                    op: ast::UnaryOp::Deref,
                    operand: this,
                },
                whole,
            );
            (stmts, Some(copy))
        }
    };
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc(stmts),
            tail,
            is_unsafe: false,
        },
        whole,
    );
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
    let scrutinee = ctx.alloc_expr(Expr::Path(Res::Local(receiver)), at);
    if let Some(function) = discriminant_value_fn(items, ctx.module) {
        let callee = ctx.alloc_expr(Expr::Path(Res::Function(function)), at);
        let bits = alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([scrutinee]),
            },
            at,
        );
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
    alloc_expr!(
        ctx,
        Expr::Match {
            scrutinee,
            arms: ctx.lists.alloc(arms),
        },
        at,
    )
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
            let default = match items.lang_traits.get(&Symbol::intern("Default")) {
                Some(&t) => Res::Assoc {
                    ty: None,
                    trait_: Some(t),
                    name: Symbol::intern("default"),
                },
                None => Res::Err,
            };
            let fields: Vec<(Symbol, ExprId)> = s
                .fields
                .iter()
                .map(|f| {
                    let at = f.def_range;
                    let callee = ctx.alloc_expr(Expr::Path(default), at);
                    ctx.source_map.segments.insert(callee, at);
                    let call = alloc_expr!(
                        ctx,
                        Expr::Call {
                            callee,
                            args: ctx.lists.alloc([]),
                        },
                        at,
                    );
                    (f.name, call)
                })
                .collect();
            let record = alloc_expr!(
                ctx,
                Expr::Record {
                    target: RecordTarget::Nominal(strukt, 0),
                    fields: ctx.lists.alloc(fields),
                    spread: None,
                },
                whole,
            );
            let names: Vec<TextRange> = s.fields.iter().map(|f| f.name_range).collect();
            ctx.source_map.expr_fields.insert(record, names);
            ctx.source_map.paths.insert(record, whole);
            record
        }
    };
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc([]),
            tail: Some(value),
            is_unsafe: false,
        },
        whole,
    );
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
    let mut params = Vec::new();
    let mut bindings = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("f")] {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        bindings.push(binding);
    }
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
        let f = ctx.alloc_expr(Expr::Path(Res::Local(formatter)), at);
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
                let base = ctx.alloc_expr(Expr::Path(Res::Local(this)), at);
                let place = ctx.alloc_expr(
                    Expr::Field {
                        expr: base,
                        name: field.name,
                    },
                    at,
                );
                ctx.source_map.expr_fields.insert(place, [field.name_range]);
                let place = derived_field_value(ctx, s.repr_pack.is_some(), place, at);
                let reference = ctx.alloc_expr(
                    Expr::Ref {
                        mutable: false,
                        expr: place,
                    },
                    at,
                );
                if i + 1 < s.fields.len() {
                    return reference;
                }
                // An unsized last field is passed as `&&self.x`, as rustc
                // passes every last field: a `&&T` coerces to `&dyn Debug`
                // where a `&T` cannot.
                ctx.alloc_expr(
                    Expr::Ref {
                        mutable: false,
                        expr: reference,
                    },
                    at,
                )
            };
            write(&mut ctx, s.name, s.kind, &s.fields, whole, &mut field_value)
        }
        Some(variants) => {
            let mut arms = Vec::new();
            for (v, variant) in variants.iter().enumerate() {
                let (pat, mine) = variant_pat(&mut ctx, strukt, v as u32, "__self_");
                let mut field_value = |ctx: &mut Ctx<'_>, i: usize, at: TextRange| {
                    ctx.alloc_expr(Expr::Path(Res::Local(mine[i])), at)
                };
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
            let mut scrutinee = ctx.alloc_expr(Expr::Path(Res::Local(bindings[0])), whole);
            if variants.is_empty() {
                // `match *self {}`, as a reference is never empty.
                let operand = scrutinee;
                scrutinee = ctx.alloc_expr(
                    Expr::Unary {
                        op: ast::UnaryOp::Deref,
                        operand,
                    },
                    whole,
                );
            }
            alloc_expr!(
                ctx,
                Expr::Match {
                    scrutinee,
                    arms: ctx.lists.alloc(arms),
                },
                whole,
            )
        }
    };
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc([]),
            tail: Some(value),
            is_unsafe: false,
        },
        whole,
    );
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
    let mut params = Vec::new();
    let mut bindings = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("state")] {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        bindings.push(binding);
    }
    let hash = match items.lang_traits.get(&Symbol::intern("Hash")) {
        Some(&t) => Res::Assoc {
            ty: None,
            trait_: Some(t),
            name: Symbol::intern("hash"),
        },
        None => Res::Err,
    };
    let state = bindings[1];
    // `Hash::hash(value, state);`
    let call = |ctx: &mut Ctx<'_>, value: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(hash), at);
        ctx.source_map.segments.insert(callee, at);
        let f = ctx.alloc_expr(Expr::Path(Res::Local(state)), at);
        let expr = alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([value, f]),
            },
            at,
        );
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
                let base = ctx.alloc_expr(Expr::Path(Res::Local(bindings[0])), at);
                let place = ctx.alloc_expr(
                    Expr::Field {
                        expr: base,
                        name: field.name,
                    },
                    at,
                );
                ctx.source_map.expr_fields.insert(place, [field.name_range]);
                let place = derived_field_value(&mut ctx, s.repr_pack.is_some(), place, at);
                let value = ctx.alloc_expr(
                    Expr::Ref {
                        mutable: false,
                        expr: place,
                    },
                    at,
                );
                stmts.push(call(&mut ctx, value, at));
            }
        }
        Some(variants) => {
            if variants.len() > 1 {
                // `let __self_discr = discriminant_value(self) as isize;
                // Hash::hash(&__self_discr, state);`
                let init = derived_discriminant(&mut ctx, strukt, bindings[0], whole);
                let binding = ctx.bindings.alloc(Binding {
                    name: Symbol::intern("__self_discr"),
                    mutable: false,
                    by_ref: None,
                });
                let pat = ctx.alloc_pat(Pat::Bind { binding, sub: None }, whole);
                stmts.push(Stmt::Let {
                    pat,
                    ty: None,
                    init: Some(init),
                    else_branch: None,
                });
                let discr = ctx.alloc_expr(Expr::Path(Res::Local(binding)), whole);
                let value = ctx.alloc_expr(
                    Expr::Ref {
                        mutable: false,
                        expr: discr,
                    },
                    whole,
                );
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
                        let value = ctx.alloc_expr(Expr::Path(Res::Local(b)), at);
                        call(&mut ctx, value, at)
                    })
                    .collect();
                let body = alloc_expr!(
                    ctx,
                    Expr::Block {
                        stmts: ctx.lists.alloc(calls),
                        tail: None,
                        is_unsafe: false,
                    },
                    variant.def_range,
                );
                arms.push(MatchArm {
                    pat,
                    guard: None,
                    body,
                });
            }
            let mut scrutinee = ctx.alloc_expr(Expr::Path(Res::Local(bindings[0])), whole);
            if variants.is_empty() {
                // `match *self {}`, as a reference is never empty.
                let operand = scrutinee;
                scrutinee = ctx.alloc_expr(
                    Expr::Unary {
                        op: ast::UnaryOp::Deref,
                        operand,
                    },
                    whole,
                );
            }
            let matched = alloc_expr!(
                ctx,
                Expr::Match {
                    scrutinee,
                    arms: ctx.lists.alloc(arms),
                },
                whole,
            );
            stmts.push(Stmt::Expr {
                expr: matched,
                has_semicolon: true,
            });
        }
    }
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc(stmts),
            tail: None,
            is_unsafe: false,
        },
        whole,
    );
    ctx.finish(params, root)
}

/// The body of the constructor function of tuple struct or variant
/// `strukt`, `variant`: `S(_0, _1)`, of its parameters.
fn ctor_body(
    items: &ItemTree,
    function: FunctionId,
    strukt: StructId,
    variant: u32,
) -> LoweredBody {
    let data = &items.functions[function];
    let s = &items.structs[strukt];
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    let at = data.name_range;
    let mut params = Vec::new();
    let mut values = Vec::new();
    for i in 0..data.params.len() {
        let binding = ctx.bindings.alloc(Binding {
            name: Symbol::intern(&format!("_{i}")),
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, at));
        values.push(ctx.alloc_expr(Expr::Path(Res::Local(binding)), at));
    }
    let callee = match s.variants {
        Some(_) => Res::Variant(strukt, variant),
        None => Res::Struct(strukt),
    };
    let callee = ctx.alloc_expr(Expr::Path(callee), at);
    let value = alloc_expr!(
        ctx,
        Expr::Call {
            callee,
            args: ctx.lists.alloc(values),
        },
        at,
    );
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc([]),
            tail: Some(value),
            is_unsafe: false,
        },
        at,
    );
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
    let mut params = Vec::new();
    let mut receivers = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("other")] {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        receivers.push(binding);
    }
    let local = |ctx: &mut Ctx<'_>, binding: BindingId, at: TextRange| {
        ctx.alloc_expr(Expr::Path(Res::Local(binding)), at)
    };
    let binary = |ctx: &mut Ctx<'_>, op: BinaryOp, lhs: ExprId, rhs: ExprId, at: TextRange| {
        let expr = ctx.alloc_expr(Expr::Binary { op, lhs, rhs }, at);
        ctx.source_map.ops.insert(expr, at);
        expr
    };
    let truth =
        |ctx: &mut Ctx<'_>, at: TextRange| ctx.alloc_expr(Expr::Literal(Literal::Bool(true)), at);
    let mut stmts = Vec::new();
    let mut discriminants = Vec::new();
    for (&receiver, name) in receivers.iter().zip(["__self_discr", "__arg1_discr"]) {
        let callee = ctx.alloc_expr(Expr::Path(Res::Function(discriminant)), whole);
        let arg = local(&mut ctx, receiver, whole);
        let init = alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([arg]),
            },
            whole,
        );
        let binding = ctx.bindings.alloc(Binding {
            name: Symbol::intern(name),
            mutable: false,
            by_ref: None,
        });
        let pat = ctx.alloc_pat(Pat::Bind { binding, sub: None }, whole);
        stmts.push(Stmt::Let {
            pat,
            ty: None,
            init: Some(init),
            else_branch: None,
        });
        discriminants.push(local(&mut ctx, binding, whole));
    }
    let same = binary(
        &mut ctx,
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
                let operand = local(&mut ctx, binding, at);
                ctx.alloc_expr(
                    Expr::Unary {
                        op: ast::UnaryOp::Deref,
                        operand,
                    },
                    at,
                )
            });
            let eq = binary(&mut ctx, BinaryOp::Cmp(CmpOp::Eq), lhs, rhs, at);
            all = Some(match all {
                None => eq,
                Some(prev) => binary(&mut ctx, BinaryOp::Logic(LogicOp::And), prev, eq, at),
            });
        }
        let equal = all.expect("a variant with fields");
        // Another variant is not there: the discriminants are the same.
        let wild = ctx.alloc_pat(Pat::Wild, at);
        let unreached = truth(&mut ctx, at);
        let other = local(&mut ctx, receivers[1], at);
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
        let body = alloc_expr!(
            ctx,
            Expr::Match {
                scrutinee: other,
                arms: ctx.lists.alloc(inner),
            },
            at,
        );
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
        let scrutinee = local(&mut ctx, receivers[0], whole);
        let fields = alloc_expr!(
            ctx,
            Expr::Match {
                scrutinee,
                arms: ctx.lists.alloc(arms),
            },
            whole,
        );
        binary(&mut ctx, BinaryOp::Logic(LogicOp::And), same, fields, whole)
    };
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc(stmts),
            tail: Some(tail),
            is_unsafe: false,
        },
        whole,
    );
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
    let mut params = Vec::new();
    let mut receivers = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("other")]
        .into_iter()
        .take(data.params.len())
    {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        receivers.push(binding);
    }
    let local = |ctx: &mut Ctx<'_>, binding: BindingId, at: TextRange| {
        ctx.alloc_expr(Expr::Path(Res::Local(binding)), at)
    };
    // `Tr::method(arg)`, for the lang trait `lang` or the function at
    // `path` in `core`.
    let call = |ctx: &mut Ctx<'_>, callee: Res, arg: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(callee), at);
        ctx.source_map.segments.insert(callee, at);
        alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([arg]),
            },
            at,
        )
    };
    let lang_method = |lang: &str, method: &str| match items.lang_traits.get(&Symbol::intern(lang))
    {
        Some(&t) => Res::Assoc {
            ty: None,
            trait_: Some(t),
            name: Symbol::intern(method),
        },
        None => Res::Err,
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
                        let arg = local(&mut ctx, b, f.def_range);
                        call(&mut ctx, lang_method("clone", "clone"), arg, f.def_range)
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
                        let operand = local(ctx, binding, at);
                        ctx.alloc_expr(
                            Expr::Unary {
                                op: ast::UnaryOp::Deref,
                                operand,
                            },
                            at,
                        )
                    };
                    let (lhs, rhs) = (deref(&mut ctx, a), deref(&mut ctx, b));
                    let eq = ctx.alloc_expr(
                        Expr::Binary {
                            op: BinaryOp::Cmp(CmpOp::Eq),
                            lhs,
                            rhs,
                        },
                        at,
                    );
                    ctx.source_map.ops.insert(eq, at);
                    all = Some(match all {
                        None => eq,
                        Some(prev) => {
                            let and = ctx.alloc_expr(
                                Expr::Binary {
                                    op: BinaryOp::Logic(LogicOp::And),
                                    lhs: prev,
                                    rhs: eq,
                                },
                                at,
                            );
                            ctx.source_map.ops.insert(and, at);
                            and
                        }
                    });
                }
                let at = variant.def_range;
                let equal =
                    all.unwrap_or_else(|| ctx.alloc_expr(Expr::Literal(Literal::Bool(true)), at));
                // Another variant is unequal.
                let wild = ctx.alloc_pat(Pat::Wild, at);
                let unequal = ctx.alloc_expr(Expr::Literal(Literal::Bool(false)), at);
                let other = local(&mut ctx, receivers[1], at);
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
                alloc_expr!(
                    ctx,
                    Expr::Match {
                        scrutinee: other,
                        arms: ctx.lists.alloc(arms),
                    },
                    at,
                )
            }
            Derive::PartialOrd | Derive::Ord => unreachable!("made by `derived_ord_body`"),
            Derive::Default => unreachable!("made by `derived_default_body`"),
            Derive::Debug => unreachable!("made by `derived_debug_body`"),
            Derive::Hash => unreachable!("made by `derived_hash_body`"),
            Derive::Eq | Derive::Copy => {
                let check = if copies {
                    assert_clone
                } else {
                    lang_method("total_eq", "assert_receiver_is_total_eq")
                };
                let stmts: Vec<Stmt> = variant
                    .fields
                    .iter()
                    .zip(&mine)
                    .map(|(f, &b)| {
                        let arg = local(&mut ctx, b, f.def_range);
                        Stmt::Expr {
                            expr: call(&mut ctx, check, arg, f.def_range),
                            has_semicolon: true,
                        }
                    })
                    .collect();
                alloc_expr!(
                    ctx,
                    Expr::Block {
                        stmts: ctx.lists.alloc(stmts),
                        tail: None,
                        is_unsafe: false,
                    },
                    variant.def_range,
                )
            }
        };
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
        });
    }
    let mut scrutinee = local(&mut ctx, receivers[0], whole);
    if variants.is_empty() {
        // `match *self {}`, as a reference is never empty.
        let operand = scrutinee;
        scrutinee = ctx.alloc_expr(
            Expr::Unary {
                op: ast::UnaryOp::Deref,
                operand,
            },
            whole,
        );
    }
    let matched = alloc_expr!(
        ctx,
        Expr::Match {
            scrutinee,
            arms: ctx.lists.alloc(arms),
        },
        whole,
    );
    let root = if copies {
        // `{ match self { .. }; *self }`
        let this = local(&mut ctx, receivers[0], whole);
        let copy = ctx.alloc_expr(
            Expr::Unary {
                op: ast::UnaryOp::Deref,
                operand: this,
            },
            whole,
        );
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
        alloc_expr!(
            ctx,
            Expr::Block {
                stmts: ctx.lists.alloc([]),
                tail: Some(matched),
                is_unsafe: false,
            },
            whole,
        )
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
    let mut params = Vec::new();
    let mut receivers = Vec::new();
    for name in [kw::SelfLower, Symbol::intern("other")] {
        let binding = ctx.bindings.alloc(Binding {
            name,
            mutable: false,
            by_ref: None,
        });
        params.push(ctx.alloc_pat(Pat::Bind { binding, sub: None }, data.def_range));
        receivers.push(binding);
    }
    let partial = derive == Derive::PartialOrd;
    let (lang, method) = if partial {
        ("partial_ord", "partial_cmp")
    } else {
        ("Ord", "cmp")
    };
    let compare = match items.lang_traits.get(&Symbol::intern(lang)) {
        Some(&t) => Res::Assoc {
            ty: None,
            trait_: Some(t),
            name: Symbol::intern(method),
        },
        None => Res::Err,
    };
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
    let local = |ctx: &mut Ctx<'_>, binding: BindingId, at: TextRange| {
        ctx.alloc_expr(Expr::Path(Res::Local(binding)), at)
    };
    let borrow = |ctx: &mut Ctx<'_>, expr: ExprId, at: TextRange| {
        ctx.alloc_expr(
            Expr::Ref {
                mutable: false,
                expr,
            },
            at,
        )
    };
    // `PartialOrd::partial_cmp(a, b)`
    let call = |ctx: &mut Ctx<'_>, a: ExprId, b: ExprId, at: TextRange| {
        let callee = ctx.alloc_expr(Expr::Path(compare), at);
        ctx.source_map.segments.insert(callee, at);
        alloc_expr!(
            ctx,
            Expr::Call {
                callee,
                args: ctx.lists.alloc([a, b]),
            },
            at,
        )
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
                alloc_expr!(
                    ctx,
                    Expr::Call {
                        callee,
                        args: ctx.lists.alloc([inner]),
                    },
                    at,
                )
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
            let decided = local(ctx, binding, at);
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
            result = alloc_expr!(
                ctx,
                Expr::Match {
                    scrutinee: comparison,
                    arms: ctx.lists.alloc(arms),
                },
                at,
            );
        }
        result
    };
    let (stmts, tail) = match s.variants.as_deref() {
        None => {
            let mut comparisons = Vec::new();
            for f in s.fields.iter() {
                let at = f.def_range;
                let [a, b] = [receivers[0], receivers[1]].map(|binding| {
                    let base = local(&mut ctx, binding, at);
                    let place = ctx.alloc_expr(
                        Expr::Field {
                            expr: base,
                            name: f.name,
                        },
                        at,
                    );
                    ctx.source_map.expr_fields.insert(place, [f.name_range]);
                    let place = derived_field_value(&mut ctx, s.repr_pack.is_some(), place, at);
                    borrow(&mut ctx, place, at)
                });
                comparisons.push((call(&mut ctx, a, b, at), at));
            }
            (Vec::new(), chain(&mut ctx, comparisons, whole))
        }
        Some([]) => {
            // `match *self {}`, as a reference is never empty.
            let operand = local(&mut ctx, receivers[0], whole);
            let scrutinee = ctx.alloc_expr(
                Expr::Unary {
                    op: ast::UnaryOp::Deref,
                    operand,
                },
                whole,
            );
            let empty = Expr::Match {
                scrutinee,
                arms: ctx.lists.alloc([]),
            };
            (Vec::new(), ctx.alloc_expr(empty, whole))
        }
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
                let binding = ctx.bindings.alloc(Binding {
                    name: Symbol::intern(name),
                    mutable: false,
                    by_ref: None,
                });
                let pat = ctx.alloc_pat(Pat::Bind { binding, sub: None }, whole);
                stmts.push(Stmt::Let {
                    pat,
                    ty: None,
                    init: Some(init),
                    else_branch: None,
                });
                discriminants.push(binding);
            }
            let by_discriminant = |ctx: &mut Ctx<'_>, at: TextRange| {
                let [a, b] = [discriminants[0], discriminants[1]].map(|binding| {
                    let value = local(ctx, binding, at);
                    borrow(ctx, value, at)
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
                        let (a, b) = (local(&mut ctx, a, at), local(&mut ctx, b, at));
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
                let other = local(&mut ctx, receivers[1], at);
                let body = alloc_expr!(
                    ctx,
                    Expr::Match {
                        scrutinee: other,
                        arms: ctx.lists.alloc(inner),
                    },
                    at,
                );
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
                let scrutinee = local(&mut ctx, receivers[0], whole);
                alloc_expr!(
                    ctx,
                    Expr::Match {
                        scrutinee,
                        arms: ctx.lists.alloc(arms),
                    },
                    whole,
                )
            };
            (stmts, tail)
        }
    };
    let root = alloc_expr!(
        ctx,
        Expr::Block {
            stmts: ctx.lists.alloc(stmts),
            tail: Some(tail),
            is_unsafe: false,
        },
        whole,
    );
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
            alloc_expr!(
                ctx,
                Expr::Call {
                    callee,
                    args: ctx.lists.alloc(values),
                },
                at,
            )
        }
        StructKind::Record => {
            let names: Vec<Symbol> = variant.fields.iter().map(|f| f.name).collect();
            let ranges: Vec<TextRange> = variant.fields.iter().map(|f| f.name_range).collect();
            let id = alloc_expr!(
                ctx,
                Expr::Record {
                    target: RecordTarget::Nominal(strukt, v),
                    fields: ctx.lists.alloc(names.into_iter().zip(values)),
                    spread: None,
                },
                at,
            );
            ctx.source_map.expr_fields.insert(id, ranges);
            ctx.source_map.paths.insert(id, at);
            id
        }
    }
}

/// The names `node`'s parameters and `let` statements bind before
/// offset `at`, in the nodes around `at` only: what code at `at` sees.
pub(crate) fn visible_bindings<'t>(node: SyntaxNode<'t>, at: u32, out: &mut Vec<&'t str>) {
    let names = |pat: SyntaxNode<'t>, out: &mut Vec<&'t str>| {
        let idents = pat.descendants().filter_map(ast::IdentPat::cast);
        out.extend(idents.filter_map(|p| p.name()).map(|n| n.text()));
    };
    if let Some(loop_) = ast::ForExpr::cast(node)
        && loop_
            .loop_body()
            .is_some_and(|body| body.syntax().text_range().start() <= at)
        && let Some(pat) = loop_.pat()
    {
        names(pat.syntax(), out);
    }
    if let Some(arm) = ast::MatchArm::cast(node)
        && let Some(pat) = arm.pat()
        && pat.syntax().text_range().end() <= at
    {
        names(pat.syntax(), out);
    }
    let condition = if let Some(if_) = ast::IfExpr::cast(node) {
        if_.then_branch()
            .filter(|body| body.syntax().text_range().contains(at))
            .and_then(|_| if_.condition())
    } else if let Some(while_) = ast::WhileExpr::cast(node) {
        while_
            .loop_body()
            .filter(|body| body.syntax().text_range().contains(at))
            .and_then(|_| while_.condition())
    } else {
        None
    };
    if let Some(condition) = condition {
        for let_ in condition
            .syntax()
            .descendants()
            .filter_map(ast::LetExpr::cast)
        {
            if let Some(pat) = let_.pat() {
                names(pat.syntax(), out);
            }
        }
    }
    for child in node.children() {
        let range = child.text_range();
        if range.start() >= at {
            break;
        }
        if range.end() > at {
            visible_bindings(child, at, out);
        } else if child.kind() == flux_syntax::SyntaxKind::PARAM_LIST {
            names(child, out);
        } else if let Some(pat) = ast::LetStmt::cast(child).and_then(|l| l.pat()) {
            names(pat.syntax(), out);
        }
    }
}

/// Where the body being lowered is, for the blocks with items in it and
/// the names it cannot see.
#[derive(Clone, Copy)]
struct Place<'a> {
    tree: &'a SyntaxTree,
    file: crate::FileId,
    /// The function whose body it is, if it is one's.
    function: Option<FunctionId>,
    /// Where its item starts: bindings of functions around it before
    /// this are what it cannot capture.
    item_start: u32,
}

struct ExpandedBody<'a> {
    parse: Cow<'a, Parse>,
    file: Option<FileId>,
    builtin: Option<crate::Builtin>,
    asm: Option<Arc<macros::inline_asm::AsmLayout>>,
}

/// Expansion can leave no tokens, statements without a value, or a tail
/// expression. Items and semicolons remain barriers even without HIR statements.
enum StmtExpansion {
    Empty,
    Unit,
    Expr(ExprId),
}

impl StmtExpansion {
    fn tail(self) -> Option<ExprId> {
        match self {
            Self::Expr(expr) => Some(expr),
            Self::Empty | Self::Unit => None,
        }
    }
}

struct Ctx<'a> {
    /// Where the body is; `None` for one made rather than lowered.
    place: Option<Place<'a>>,
    /// [`Body::block_modules`].
    block_modules: ArenaMap<Expr, ModuleId>,
    /// [`Body::const_blocks`].
    const_blocks: ArenaMap<Expr, ()>,
    move_captures: ArenaMap<Binding, ()>,
    async_closure_bodies: ArenaMap<Expr, bool>,
    items: &'a ItemTree,
    owner: Option<Owner>,
    /// Lowering a function in an `impl` block, where `Self` means its
    /// type: `self_target`, unless that did not resolve.
    in_impl: bool,
    self_target: Option<ImplTarget>,
    /// In a trait or a trait's `impl` block, where `Self` may be any
    /// type, and `Self::f` is left to type checking.
    self_is_any: bool,
    /// The module the function is in, where its names are resolved.
    module: ModuleId,
    /// The generic parameters in scope: the `impl` block's, then the
    /// function's.
    generics: Vec<Symbol>,
    /// Those of them that are const parameters, which are values.
    const_params: Vec<Symbol>,
    lists: BodyLists,
    // Entries before a recursive list's mark belong to its parents. Each
    // completed list drains only its suffix, retaining scratch capacity.
    field_scratch: Vec<(Symbol, ExprId)>,
    pat_field_scratch: Vec<(Symbol, PatId)>,
    field_range_scratch: Vec<TextRange>,
    pat_field_range_scratch: Vec<(TextRange, TextRange)>,
    param_type_scratch: Vec<Option<TypeRefId>>,
    expr_scratch: Vec<ExprId>,
    stmt_scratch: Vec<Stmt>,
    arm_scratch: Vec<MatchArm>,
    pat_scratch: Vec<PatId>,
    exprs: Arena<Expr>,
    pats: Arena<Pat>,
    bindings: Arena<Binding>,
    types: Arena<crate::TypeRef>,
    source_map: BodySourceMap,
    generic_args: ArenaMap<Expr, PathGenerics>,
    /// Bindings in scope, innermost last; a block truncates it on exit.
    scopes: Scopes,
    /// Block item scopes, with the number of locals outside each block.
    item_scopes: Vec<(ModuleId, usize)>,
    /// The bindings of the pattern being lowered so far.
    pat_binds: Vec<(Ident, BindingId)>,
    /// For each or-pattern being lowered, the bindings of its first
    /// alternative, which the others bind again.
    or_reuse: Vec<Vec<(Ident, BindingId)>>,
    pat_args: ArenaMap<Pat, PathGenerics>,
    /// [`Body::alt_by_ref`], and the entry for the binding pattern being
    /// lowered.
    alt_by_ref: ArenaMap<Pat, Option<bool>>,
    alt_mode: Option<Option<bool>>,
    /// The enclosing break targets, their labels and whether they are blocks; a
    /// closure's body starts without any.
    loops: Vec<(Option<Ident>, ExprId, bool)>,
    /// Lowering a closure's body, where `break` cannot leave a loop
    /// outside it.
    in_closure: bool,
    in_async: bool,
    /// Lowering an anonymous constant in this function's signature or
    /// body, whose locals it cannot use (E0435).
    anon_in: Option<FunctionId>,
    diagnostics: Vec<Diagnostic>,
    /// The `macro_rules!` macros in textual scope where the item is.
    macro_scope: Option<MacroScopeId>,
    /// The macros defined in the body so far that are in scope.
    local_macros: Vec<(Symbol, LocalMacro)>,
    /// How many macro expansions the code being lowered is in.
    expansion_depth: u32,
    elidable_expansion_root: Option<(*const SyntaxTree, flux_syntax::NodeId)>,
    /// File of the retained expansion currently being lowered.
    expansion_file: Option<FileId>,
    /// A tail macro invocation requires an expression until a block is entered.
    macro_tail_is_expr: bool,
    /// For each hygiene context an expansion made, the context its
    /// tokens had in the definition, and for a macro defined in this
    /// body, how many bindings and loops were in scope there: its
    /// tokens see those.
    ctxt_parents: FxHashMap<u32, (u32, Option<(usize, usize)>)>,
    /// The hygiene context of the path being resolved.
    path_ctxt: u32,
}

/// A macro defined in the body being lowered, with how many bindings
/// and loops were in scope at its definition.
/// What lowering a macro expansion in a body changed, to restore after.
struct ExpansionScope {
    outer_file: Option<FileId>,
    /// Types in the expansion are lowered from its file, while it lives.
    types: Option<crate::item_tree::TypesFile>,
}

struct LocalMacro {
    def: MacroDef,
    bindings: usize,
    loops: usize,
}

impl<'a> Ctx<'a> {
    /// Lowering an item in `module`, in the `impl` block or trait
    /// `owner`, with its own generic parameters if it has any.
    fn new(
        items: &'a ItemTree,
        module: ModuleId,
        owner: Option<Owner>,
        own: Option<&crate::Generics>,
    ) -> Ctx<'a> {
        let generics = items
            .owner_generics(owner)
            .into_iter()
            .chain(own)
            .flat_map(|g| g.params.iter().map(|p| p.name))
            .collect();
        let const_params = items
            .owner_generics(owner)
            .into_iter()
            .chain(own)
            .flat_map(|g| g.params.iter().filter(|p| p.is_const()).map(|p| p.name))
            .collect();
        let imp = owner.and_then(Owner::as_impl).map(|i| &items.impls[i]);
        Ctx {
            place: None,
            block_modules: ArenaMap::new(),
            const_blocks: ArenaMap::new(),
            move_captures: ArenaMap::new(),
            async_closure_bodies: ArenaMap::new(),
            items,
            owner,
            module,
            generics,
            const_params,
            in_impl: owner.is_some(),
            // A trait's block for a struct may use its constructor as
            // `Self`.
            self_target: imp.and_then(|imp| {
                imp.target.or_else(|| match &imp.self_ty {
                    TypeRef::Path(path) => match items.resolve(imp.module, path, Ns::Types) {
                        Ok(Resolved::Def(Def::Struct(s))) => Some(ImplTarget::Struct(s)),
                        Ok(Resolved::Def(Def::TypeAlias(a))) => items.alias_target(a),
                        _ => None,
                    },
                    _ => None,
                })
            }),
            self_is_any: owner.is_some_and(|o| match o {
                Owner::Trait(_) => true,
                Owner::Impl(i) => items.impls[i].trait_ref.is_some(),
            }),
            lists: BodyLists::default(),
            field_scratch: Vec::new(),
            pat_field_scratch: Vec::new(),
            field_range_scratch: Vec::new(),
            pat_field_range_scratch: Vec::new(),
            param_type_scratch: Vec::new(),
            expr_scratch: Vec::new(),
            stmt_scratch: Vec::new(),
            arm_scratch: Vec::new(),
            pat_scratch: Vec::new(),
            exprs: Arena::new(),
            pats: Arena::new(),
            bindings: Arena::new(),
            types: Arena::new(),
            source_map: BodySourceMap::default(),
            generic_args: ArenaMap::new(),
            scopes: Scopes::new(),
            item_scopes: Vec::new(),
            pat_binds: Vec::new(),
            or_reuse: Vec::new(),
            pat_args: ArenaMap::new(),
            alt_by_ref: ArenaMap::new(),
            alt_mode: None,
            loops: Vec::new(),
            in_closure: false,
            in_async: false,
            anon_in: None,
            diagnostics: Vec::new(),
            macro_scope: None,
            local_macros: Vec::new(),
            expansion_depth: 0,
            elidable_expansion_root: None,
            expansion_file: None,
            macro_tail_is_expr: false,
            ctxt_parents: FxHashMap::default(),
            path_ctxt: 0,
        }
    }

    fn finish(mut self, params: Vec<PatId>, root: ExprId) -> LoweredBody {
        let params = self.lists.alloc(params);
        LoweredBody {
            body: Body {
                lists: self.lists,
                exprs: self.exprs,
                pats: self.pats,
                bindings: self.bindings,
                types: self.types,
                params,
                generic_args: self.generic_args,
                pat_generic_args: self.pat_args,
                alt_by_ref: self.alt_by_ref,
                root,
                block_modules: self.block_modules,
                const_blocks: self.const_blocks,
                move_captures: self.move_captures,
                async_closure_bodies: self.async_closure_bodies,
            },
            source_map: self.source_map,
            diagnostics: self.diagnostics,
        }
    }
    /// The local `name` written with hygiene context `ctxt`: one bound
    /// with that context, or, for a token of a macro defined in this
    /// body, one in scope at the definition, as its tokens had there.
    fn lookup_local(&self, name: Symbol, ctxt: u32) -> Option<BindingId> {
        let mut ident = Ident::new(name, ctxt);
        let mut limit = usize::MAX;
        // Block items are unhygienic: they also shadow definition-site
        // locals of a macro called inside the block.
        let start = self
            .item_scopes
            .iter()
            .rev()
            .find_map(|&(module, start)| {
                (self.items.def_map.scopes[module.index()]
                    .values
                    .contains_key(&name)
                    || self.items.def_map.failed_imports.contains(&(module, name)))
                .then_some(start)
            })
            .unwrap_or(0);
        loop {
            if let Some(binding) = self.scopes.get_between(ident, start, limit) {
                return Some(binding);
            }
            match self.ctxt_parents.get(&ident.ctxt) {
                Some(&(parent, Some((bindings, _)))) => {
                    ident.ctxt = parent;
                    limit = limit.min(bindings);
                }
                _ => return None,
            }
        }
    }

    /// The break target labeled `label`, found as [`Ctx::lookup_local`] finds
    /// locals.
    fn find_label(&self, label: Ident) -> Option<(ExprId, bool)> {
        let mut label = label;
        let mut limit = self.loops.len();
        loop {
            let found = self.loops[..limit]
                .iter()
                .rev()
                .find(|(l, _, _)| *l == Some(label));
            if let Some(&(_, id, block)) = found {
                return Some((id, block));
            }
            match self.ctxt_parents.get(&label.ctxt) {
                Some(&(parent, Some((_, loops)))) => {
                    label.ctxt = parent;
                    limit = limit.min(loops);
                }
                _ => return None,
            }
        }
    }

    /// The file whose node identities `node` uses, if it was retained.
    /// Starts lowering the expansion of `call`, in `file` if collection
    /// retained it. Types there use the anonymous constants collection
    /// found in it; others cannot have any.
    fn enter_expansion(&mut self, call: SyntaxNode<'_>, file: Option<FileId>) -> ExpansionScope {
        let types = file
            .filter(|_| {
                self.syntax_file(call)
                    .and_then(|outer| self.items.body_expansions.get(&(outer, call.id())))
                    .is_some_and(|expansion| expansion.anon_consts)
            })
            .map(crate::item_tree::TypesFile::enter);
        if types.is_none() {
            crate::item_tree::body_expansion(1);
        }
        self.expansion_depth += 1;
        ExpansionScope {
            outer_file: std::mem::replace(&mut self.expansion_file, file),
            types,
        }
    }

    fn leave_expansion(&mut self, scope: ExpansionScope) {
        self.expansion_file = scope.outer_file;
        self.expansion_depth -= 1;
        if scope.types.is_none() {
            crate::item_tree::body_expansion(-1);
        }
    }

    fn syntax_file(&self, node: SyntaxNode<'_>) -> Option<FileId> {
        self.expansion_file
            .filter(|file| std::ptr::eq(node.tree(), self.items.files[file].parse.tree()))
            .or_else(|| {
                self.place
                    .filter(|p| std::ptr::eq(node.tree(), p.tree))
                    .map(|p| p.file)
            })
    }

    /// The file the body is written in, not an expansion's.
    fn real_file(&self) -> FileId {
        self.expansion_file
            .or(self.place.map(|place| place.file))
            .map(|file| self.items.real_file(file))
            .unwrap_or(FileId::UNKNOWN)
    }

    /// Expands the macro call `node` as `fragment`, reporting why not if
    /// it cannot.
    fn expand(&mut self, node: SyntaxNode<'_>, fragment: Fragment) -> Option<ExpandedBody<'a>> {
        self.expand_in(node, fragment, self.syntax_file(node))
    }

    fn expand_in(
        &mut self,
        node: SyntaxNode<'_>,
        fragment: Fragment,
        file: Option<FileId>,
    ) -> Option<ExpandedBody<'a>> {
        let path = node.children().find_map(ast::Path::cast)?;
        let resolved = macros::resolve(
            self.items,
            path,
            &self.local_macros,
            self.macro_scope,
            self.module,
        );
        let (def, local) = match resolved {
            Ok(macros::Resolved::Def(id)) => (self.items.macros[id].clone(), None),
            Ok(macros::Resolved::Local(l)) => (l.def.clone(), Some((l.bindings, l.loops))),
            Err(d) => {
                self.diagnostics.push(d);
                return None;
            }
        };
        let builtin = def.kind.builtin();
        if self.expansion_depth as usize >= self.items.macro_recursion_limit(self.module) {
            self.error(
                node.text_range(),
                format!("recursion limit reached while expanding `{}!`", def.name),
            );
            return None;
        }
        let site = CallSite {
            read_text: crate::source::SourceDb::read_include_str,
            scope: self.macro_scope,
            items: self.items,
            krate: self.items.modules[self.module].krate,
            module: self.module,
            real_file: self.real_file(),
        };
        if let Some(cached) = file.and_then(|f| self.items.body_expansions.get(&(f, node.id())))
            && cached.fragment == fragment
        {
            let collected = &self.items.macros[cached.definition];
            if (
                collected.krate,
                collected.file,
                collected.name_range,
                collected.group,
            ) != (def.krate, def.file, def.name_range, def.group)
            {
                self.error(
                    node.text_range(),
                    "body macro resolution changes after item collection are not supported yet",
                );
                return None;
            }
            for &(new, old) in &cached.ctxts {
                self.ctxt_parents.insert(new, (old, local));
            }
            let parse = &self.items.files[&cached.file].parse;
            return Some(ExpandedBody {
                parse: Cow::Borrowed(parse),
                file: Some(cached.file),
                builtin,
                asm: cached.asm.clone(),
            });
        }
        let expansion = macros::expand(&def, node, &site, fragment, &mut self.diagnostics)?;
        if expansion.included_path.is_some() {
            self.error(
                node.text_range(),
                "source inclusion after body item collection is not supported yet",
            );
            return None;
        }
        for (new, old) in expansion.ctxts {
            self.ctxt_parents.insert(new, (old, local));
        }
        Some(ExpandedBody {
            parse: Cow::Owned(expansion.parse),
            file: None,
            builtin,
            asm: expansion.asm,
        })
    }

    /// Expands the macro calls in type position in `node`, for
    /// `lower_type` to find.
    fn expand_types_in(&mut self, node: SyntaxNode<'_>) {
        let mut diagnostics = Vec::new();
        expand_types(
            node,
            self.syntax_file(node),
            &mut diagnostics,
            &mut |call, file, _| {
                let outer = std::mem::replace(&mut self.expansion_file, file);
                self.expansion_depth += 1;
                let parse = self
                    .expand_in(call, Fragment::Type, file)
                    .map(|expanded| (expanded.parse.into_owned(), expanded.file));
                self.expansion_depth -= 1;
                self.expansion_file = outer;
                parse
            },
        );
        self.diagnostics.extend(diagnostics);
    }

    /// `macro_rules! name { .. }` in a body: in scope until its block
    /// ends.
    fn define_local_macro(&mut self, node: SyntaxNode<'_>) {
        let krate = self.items.modules[self.module].krate;
        let file = self.real_file();
        let retained = self
            .syntax_file(node)
            .and_then(|file| self.items.body_macro_definitions.get(&(file, node.id())))
            .map(|&id| self.items.macros[id].clone());
        if let Some(def) = retained.or_else(|| {
            MacroDef::from_rules(
                node,
                krate,
                file,
                self.items.edition(self.module),
                false,
                &mut self.diagnostics,
            )
        }) {
            self.local_macros.push((
                def.name,
                LocalMacro {
                    def,
                    bindings: self.scopes.len(),
                    loops: self.loops.len(),
                },
            ));
        }
    }

    fn builtin_macro(&self, call: ast::MacroExpr<'_>) -> Option<crate::Builtin> {
        let path = call.syntax().children().find_map(ast::Path::cast)?;
        match macros::resolve(
            self.items,
            path,
            &self.local_macros,
            self.macro_scope,
            self.module,
        ) {
            Ok(macros::Resolved::Def(id)) => self.items.macros[id].kind.builtin(),
            Ok(macros::Resolved::Local(local)) => local.def.kind.builtin(),
            Err(_) => None,
        }
    }

    /// A macro call in expression position.
    fn lower_macro_expr(&mut self, m: ast::MacroExpr<'_>, range: TextRange) -> ExprId {
        self.lower_macro_expr_optional(m, range, false)
            .unwrap_or_else(|| self.alloc_expr(Expr::Missing, range))
    }

    fn lower_macro_expr_optional(
        &mut self,
        m: ast::MacroExpr<'_>,
        range: TextRange,
        elidable: bool,
    ) -> Option<ExprId> {
        if macros::is_macro_rules(m.syntax()) {
            self.error(
                range,
                "macro definitions are only allowed as statements here",
            );
            return Some(self.alloc_expr(Expr::Missing, range));
        }
        let Some(ExpandedBody {
            parse,
            file,
            builtin,
            asm,
        }) = self.expand(m.syntax(), Fragment::Expr)
        else {
            return Some(self.alloc_expr(Expr::Missing, range));
        };
        let root = parse.tree().root();
        let expr = root.children().find_map(ast::Expr::cast);
        let expansion = self.enter_expansion(m.syntax(), file);
        let id = if builtin == Some(crate::Builtin::Pin) {
            let value = self.lower_opt(expr, root);
            self.alloc_expr(Expr::Pin(value), range)
        } else if builtin == Some(crate::Builtin::OffsetOf) {
            if let Some(ast::Expr::TupleExpr(tuple)) = expr {
                let mut parts = tuple.fields();
                let closure = parts
                    .next()
                    .and_then(|e| ast::ClosureExpr::cast(e.syntax()));
                let ty = closure
                    .and_then(|c| c.param_list())
                    .and_then(|p| p.params().next())
                    .and_then(|p| p.ty());
                let lowered = self.lower_body_type(ty);
                let container = self.alloc_type(lowered);
                let names = parts
                    .next()
                    .map(|e| e.syntax().text().to_string())
                    .unwrap_or_default();
                let fields = names
                    .trim()
                    .trim_matches('"')
                    .split('.')
                    .map(|field| Symbol::intern(field.strip_prefix("r#").unwrap_or(field)))
                    .collect();
                self.alloc_expr(Expr::OffsetOf { container, fields }, range)
            } else {
                self.alloc_expr(Expr::Missing, range)
            }
        } else if let Some(asm) = asm {
            if asm.options.naked
                && !self.place.and_then(|p| p.function)
                    .is_some_and(|f| self.items.functions[f].is_naked)
            {
                self.error(range, "`naked_asm!` can only be used in naked functions");
            }
            if let Some(ast::Expr::TupleExpr(tuple)) = expr {
                let mut fields = tuple.fields();
                let mut outputs = Vec::new();
                let mut operands = Vec::new();
                for (index, (expr, register)) in fields
                    .by_ref()
                    .take(asm.registers.len())
                    .zip(asm.registers.iter())
                    .enumerate()
                {
                    let operand =
                        if register.output_only() && matches!(expr, ast::Expr::UnderscoreExpr(_)) {
                            outputs.push((index as u32, None));
                            // Discards still reserve a register. Its value is unobserved;
                            // a scalar seed chooses the register bank without a place.
                            let seed = match register.class() {
                                crate::AsmRegister::Vreg | crate::AsmRegister::XmmReg => {
                                    Literal::Float {
                                        text: Symbol::intern("0.0"),
                                        suffix: Some(sym::f64),
                                    }
                                }
                                class => Literal::Int {
                                    value: 0,
                                    suffix: Some(if class == crate::AsmRegister::RegByte {
                                        sym::u8
                                    } else {
                                        sym::u64
                                    }),
                                },
                            };
                            self.alloc_expr(Expr::Literal(seed), expr.syntax().text_range())
                        } else {
                            self.lower_expr(expr)
                        };
                    operands.push(operand);
                }
                let operands = self.lists.alloc(operands);
                for (&index, expr) in asm.outputs.iter().zip(fields) {
                    let output = if matches!(expr, ast::Expr::UnderscoreExpr(_)) {
                        None
                    } else {
                        Some(self.lower_expr(expr))
                    };
                    outputs.push((index, output));
                }
                self.alloc_expr(
                    Expr::InlineAsm(crate::InlineAsm {
                        template: asm.template.clone(),
                        registers: asm.registers.clone(),
                        options: asm.options,
                        operands,
                        outputs: outputs.into(),
                    }),
                    range,
                )
            } else {
                self.alloc_expr(Expr::Missing, range)
            }
        } else if elidable {
            let id = expr.and_then(|expr| self.lower_elidable_expr(expr));
            self.leave_expansion(expansion);
            return id;
        } else {
            self.lower_opt(expr, root)
        };
        self.leave_expansion(expansion);
        Some(id)
    }

    /// A macro call in statement position, `semicolon` if one follows
    /// it: its expansion's statements go into `stmts`. Its last
    /// expression is the block's value if `is_tail`, and returned.
    fn lower_macro_stmts(
        &mut self,
        m: ast::MacroExpr<'_>,
        semicolon: bool,
        is_tail: bool,
    ) -> StmtExpansion {
        if macros::is_macro_rules(m.syntax()) {
            self.define_local_macro(m.syntax());
            return StmtExpansion::Unit;
        }
        let range = m.syntax().text_range();
        if self
            .builtin_macro(m)
            .is_some_and(crate::Builtin::lowers_as_expr)
        {
            let id = self.lower_macro_expr(m, range);
            if !semicolon {
                return StmtExpansion::Expr(id);
            }
            self.stmt_scratch.push(Stmt::Expr {
                expr: id,
                has_semicolon: true,
            });
            return StmtExpansion::Unit;
        }
        let Some(ExpandedBody { parse, file, .. }) = self.expand(m.syntax(), Fragment::Stmts)
        else {
            let id = self.alloc_expr(Expr::Missing, range);
            if !semicolon {
                return StmtExpansion::Expr(id);
            }
            self.stmt_scratch.push(Stmt::Expr {
                expr: id,
                has_semicolon: true,
            });
            return StmtExpansion::Unit;
        };
        let Some(root) = ast::MacroStmts::cast(parse.tree().root()) else {
            return StmtExpansion::Unit;
        };
        let expansion = self.enter_expansion(m.syntax(), file);
        let outer_tail = self.macro_tail_is_expr;
        self.macro_tail_is_expr |= is_tail
            && !semicolon
            && m.token_tree()
                .is_some_and(|tt| tt.l_curly_token().is_none());
        // A macro invoked as a statement can forward a final macro that
        // emits items, even if that inner call has no semicolon.
        let tail = self.lower_stmts(root.syntax(), root.tail_expr(), self.macro_tail_is_expr);
        self.macro_tail_is_expr = outer_tail;
        self.leave_expansion(expansion);
        match tail {
            StmtExpansion::Expr(tail) if !semicolon => StmtExpansion::Expr(tail),
            StmtExpansion::Expr(tail) => {
                self.stmt_scratch.push(Stmt::Expr {
                    expr: tail,
                    has_semicolon: true,
                });
                StmtExpansion::Unit
            }
            StmtExpansion::Empty if semicolon => StmtExpansion::Unit,
            other => other,
        }
    }

    /// Load metadata named only in body types before type inference begins.
    /// Otherwise a later annotation would expose primitive impls too late for
    /// an earlier expression in the same body.
    fn alloc_type(&mut self, ty: TypeRef) -> TypeRefId {
        self.load_type_metadata(&ty);
        self.types.alloc(ty)
    }

    fn load_type_metadata(&self, ty: &TypeRef) {
        match ty {
            TypeRef::Path(path) => self.load_path_metadata(path),
            TypeRef::Tuple(types) => {
                for ty in types {
                    self.load_type_metadata(ty);
                }
            }
            TypeRef::Ptr { pointee, .. }
            | TypeRef::Ref { pointee, .. }
            | TypeRef::Slice(pointee) => self.load_type_metadata(pointee),
            TypeRef::Array { elem, len } => {
                self.load_type_metadata(elem);
                if let crate::ArrayLenKind::Path(path) = &len.kind {
                    self.load_path_metadata(path);
                }
            }
            TypeRef::FnPtr { params, ret, .. } => {
                for ty in params {
                    self.load_type_metadata(ty);
                }
                self.load_type_metadata(ret);
            }
            TypeRef::Dyn(d) => {
                for bound in &d.bounds {
                    self.load_path_metadata(&bound.path);
                }
            }
            TypeRef::ImplTrait(t) => {
                for bound in &t.bounds {
                    self.load_path_metadata(&bound.path);
                }
            }
            TypeRef::Const(len) => {
                if let crate::ArrayLenKind::Path(path) = &len.kind {
                    self.load_path_metadata(path);
                }
            }
            _ => {}
        }
    }

    fn load_path_metadata(&self, path: &Path) {
        if let Some(qself) = &path.qself {
            self.load_type_metadata(&qself.ty);
            if let Some(trait_) = &qself.trait_ {
                self.load_path_metadata(trait_);
            }
        } else if !(path.anchor == PathAnchor::Plain
            && path
                .segments
                .first()
                .is_some_and(|n| self.generics.contains(n)))
        {
            // Ignore errors here; inference reports them with the full type
            // scope. Successful external prefixes still load their metadata.
            let _ = self.items.resolve(self.module, path, Ns::Types);
        }
        for args in path.args.iter().flatten() {
            for ty in &args.types {
                self.load_type_metadata(ty);
            }
            for binding in &args.bindings {
                self.load_type_metadata(&binding.ty);
            }
        }
    }

    fn alloc_expr(&mut self, expr: Expr, range: TextRange) -> ExprId {
        let id = self.exprs.alloc(expr);
        self.source_map.exprs.insert(id, range);
        id
    }

    fn alloc_pat(&mut self, pat: Pat, range: TextRange) -> PatId {
        let id = self.pats.alloc(pat);
        self.source_map.pats.insert(id, range);
        id
    }

    fn unsupported(&mut self, range: TextRange, what: &str) {
        unsupported(&mut self.diagnostics, range, what);
    }

    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(range, message));
    }

    /// Attributes on an expression node.
    fn check_attrs(&mut self, node: SyntaxNode<'_>) {
        let attrs = crate::cfg::Attrs::new(node.children().filter_map(ast::Attr::cast));
        self.diagnostics.extend(
            attrs
                .errors
                .iter()
                .map(|(r, m)| Diagnostic::new(*r, m.clone())),
        );
        for attr in attrs.iter() {
            if self
                .elidable_expansion_root
                .is_some_and(|(tree, id)| std::ptr::eq(tree, node.tree()) && id == node.id())
                && crate::item_tree::attr_name(attr) == Some("cfg")
                && attr
                    .meta()
                    .is_some_and(|meta| meta.unsafe_token().is_none())
            {
                continue;
            }
            if crate::item_tree::attr_name(attr) == Some("cfg")
                && !crate::item_tree::cfg_position(node)
            {
                self.unsupported(
                    attr.syntax().text_range(),
                    "conditional attributes in this position",
                );
            } else {
                check_attr(attr, &mut self.diagnostics);
            }
        }
    }

    /// Lowers `expr`, or a `Missing` covering `parent` if the parser found
    /// none (and reported it).
    fn lower_opt(&mut self, expr: Option<ast::Expr<'_>>, parent: SyntaxNode<'_>) -> ExprId {
        match expr {
            Some(expr) => self.lower_expr(expr),
            None => self.alloc_expr(Expr::Missing, parent.text_range()),
        }
    }

    fn syntax_edition(&self, node: SyntaxNode<'_>) -> flux_syntax::Edition {
        node.tokens()
            .find(|t| !t.kind().is_trivia())
            .map_or(self.items.edition(self.module), |t| t.edition())
    }

    fn lower_expr(&mut self, expr: ast::Expr<'_>) -> ExprId {
        let edition = self.syntax_edition(expr.syntax());
        let id = self.lower_expr_inner(expr);
        if matches!(expr, ast::Expr::Literal(_))
            && let Some(file) = self.syntax_file(expr.syntax())
        {
            self.source_map
                .lint_nodes
                .push((id, file, expr.syntax().id()));
        }
        if self.source_map.editions.get(id).is_none() {
            self.source_map.editions.insert(id, edition);
        }
        id
    }

    fn lower_expr_inner(&mut self, expr: ast::Expr<'_>) -> ExprId {
        let syntax = expr.syntax();
        let range = syntax.text_range();
        // A block checks its own, inner attributes included.
        if !matches!(expr, ast::Expr::BlockExpr(_)) {
            self.check_attrs(syntax);
        }
        let hir = match expr {
            ast::Expr::Literal(literal) => self.lower_literal(literal),
            ast::Expr::PathExpr(path) => return self.lower_path_expr(path, None),
            ast::Expr::ParenExpr(paren) => {
                // As rustc's AST lowering does, the expression takes the
                // parentheses' span: errors and panic locations point at
                // the `(`. Not a range, which rustc reports without them.
                // Only parentheses written in the source, not ones a
                // macro's expansion made, whose tokens have its call's
                // range (rustc widens only to a span containing the
                // expression's, in its context).
                let written = |t: Option<flux_syntax::SyntaxToken<'_>>| {
                    t.is_some_and(|t| t.text_range().len() == 1)
                };
                let in_source = written(paren.l_paren_token()) && written(paren.r_paren_token());
                let inner = paren.expr();
                let is_range = matches!(inner, Some(ast::Expr::RangeExpr(_)));
                let id = self.lower_opt(inner, syntax);
                if in_source
                    && !is_range
                    && let Some(&own) = self.source_map.exprs.get(id)
                {
                    if !self.source_map.unparenthesized.contains(id) {
                        self.source_map.unparenthesized.insert(id, own);
                    }
                    self.source_map.exprs.insert(id, range);
                }
                return id;
            }
            ast::Expr::TupleExpr(tuple) => Expr::Tuple(self.lower_expr_list(tuple.fields())),
            ast::Expr::BlockExpr(block) => return self.lower_block(block),
            ast::Expr::IfExpr(if_expr) => self.lower_if(if_expr),
            ast::Expr::LoopExpr(loop_expr) => {
                let label = self.loop_label(loop_expr.label());
                let id = self.alloc_expr(Expr::Missing, range);
                self.loops.push((label, id, false));
                let body = self.lower_opt_block(loop_expr.loop_body(), syntax);
                self.loops.pop();
                self.exprs[id] = Expr::Loop {
                    body,
                    source: LoopSource::Loop,
                };
                return id;
            }
            ast::Expr::WhileExpr(while_expr) => return self.lower_while(while_expr),
            ast::Expr::BreakExpr(break_expr) => {
                let value = break_expr.expr().map(|e| self.lower_expr(e));
                let target = self.loop_target(range, "break", break_expr.lifetime());
                Expr::Break { value, target }
            }
            ast::Expr::ContinueExpr(continue_expr) => {
                let target = self.loop_target(range, "continue", continue_expr.lifetime());
                Expr::Continue { target }
            }
            ast::Expr::ReturnExpr(return_expr) => {
                let value = return_expr.expr().map(|e| self.lower_expr(e));
                Expr::Return { value }
            }
            ast::Expr::CallExpr(call) => {
                let callee = match call.expr() {
                    // A callee's path is resolved knowing it is called, for
                    // rustc's messages.
                    Some(ast::Expr::PathExpr(path)) => {
                        self.check_attrs(path.syntax());
                        self.lower_path_expr(path, Some(range))
                    }
                    callee => self.lower_opt(callee, syntax),
                };
                let args = self.lower_call_args(call, callee);
                Expr::Call { callee, args }
            }
            ast::Expr::PrefixExpr(prefix) => {
                let operand = self.lower_opt(prefix.expr(), syntax);
                match prefix.op_kind() {
                    Some(op) => Expr::Unary { op, operand },
                    None => Expr::Missing,
                }
            }
            ast::Expr::BinExpr(bin) => {
                if bin.op_kind() == Some(BinaryOp::Assign(None))
                    && matches!(bin.lhs(), Some(ast::Expr::UnderscoreExpr(_)))
                {
                    let rhs = self.lower_opt(bin.rhs(), syntax);
                    let pat = self.alloc_pat(Pat::Wild, range);
                    return alloc_expr!(
                        self,
                        Expr::Block {
                            stmts: self.lists.alloc([Stmt::Let {
                                pat,
                                ty: None,
                                init: Some(rhs),
                                else_branch: None
                            }]),
                            tail: None,
                            is_unsafe: false,
                        },
                        range
                    );
                }
                if bin.op_kind() == Some(BinaryOp::Assign(None))
                    && let Some(
                        lhs @ (ast::Expr::TupleExpr(_)
                        | ast::Expr::ArrayExpr(_)
                        | ast::Expr::CallExpr(_)
                        | ast::Expr::RecordExpr(_)),
                    ) = bin.lhs().map(crate::item_tree::const_expr_root)
                {
                    return self.lower_destructuring_assignment(lhs, bin.rhs(), range);
                }
                let lhs = self.lower_opt(bin.lhs(), syntax);
                let rhs = self.lower_opt(bin.rhs(), syntax);
                match (bin.op_kind(), bin.op()) {
                    (Some(op), Some(token)) => {
                        let id = self.alloc_expr(Expr::Binary { op, lhs, rhs }, range);
                        self.source_map.ops.insert(id, token.text_range());
                        return id;
                    }
                    _ => Expr::Missing,
                }
            }
            ast::Expr::CastExpr(cast) => {
                let expr = self.lower_opt(cast.expr(), syntax);
                let ty_range = cast.ty().map_or(range, |t| t.syntax().text_range());
                let mut ty = self.lower_body_type(cast.ty());
                let site = ImplTraitSite::NotAllowed("cast expression types");
                reject_impl_trait(&mut ty, site, &mut self.diagnostics);
                let ty = self.alloc_type(ty);
                self.source_map.types.insert(ty, ty_range);
                Expr::Cast { expr, ty }
            }
            ast::Expr::ArrayExpr(array) => {
                let mut exprs = array.exprs();
                match array.semicolon_token() {
                    Some(semicolon) => {
                        let value = self.lower_opt(exprs.next(), syntax);
                        let size = exprs.next().map(crate::item_tree::const_expr_root);
                        let count = if matches!(size, Some(ast::Expr::UnderscoreExpr(_))) {
                            None
                        } else {
                            let mut count = crate::item_tree::lower_array_len(
                                size,
                                semicolon.text_range(),
                                &mut self.diagnostics,
                            );
                            if self.check_repeat_count(&count) {
                                count.kind = crate::ArrayLenKind::Error;
                            }
                            Some(count)
                        };
                        Expr::Repeat { value, count }
                    }
                    None => Expr::Array(self.lower_expr_list(exprs)),
                }
            }
            ast::Expr::AwaitExpr(await_) => {
                if !self.in_async {
                    self.error(
                        range,
                        "`await` is only allowed inside async functions and blocks",
                    );
                    return self.alloc_expr(Expr::Missing, range);
                }
                let value = self.lower_opt(await_.expr(), syntax);
                let stmts = self.lists.alloc([]);
                let value = self.alloc_expr(
                    Expr::Block {
                        stmts,
                        tail: Some(value),
                        is_unsafe: false,
                    },
                    range,
                );
                let value = self.alloc_expr(
                    Expr::Ref {
                        mutable: true,
                        expr: value,
                    },
                    range,
                );
                return self.coroutine_call("coroutine_await", value, range);
            }
            ast::Expr::ClosureExpr(closure) => return self.lower_closure(closure),
            ast::Expr::FieldExpr(field) => {
                let base = self.lower_opt(field.expr(), syntax);
                match field.name_ref() {
                    Some(name) => {
                        let name_range = name.syntax().text_range();
                        let id = self.alloc_expr(
                            Expr::Field {
                                expr: base,
                                name: Symbol::intern(name.text()),
                            },
                            range,
                        );
                        self.source_map.expr_fields.insert(id, [name_range]);
                        return id;
                    }
                    None => Expr::Missing,
                }
            }
            ast::Expr::ForExpr(for_expr) => return self.lower_for(for_expr),
            ast::Expr::IndexExpr(e) => {
                let base = self.lower_opt(e.base(), syntax);
                let index = self.lower_opt(e.index(), syntax);
                let id = self.alloc_expr(Expr::Index { base, index }, range);
                // From the `[`: where rustc's `Index::index` call is.
                if let Some(bracket) = e.l_brack_token() {
                    self.source_map.ops.insert(
                        id,
                        TextRange::new(bracket.text_range().start(), range.end()),
                    );
                }
                return id;
            }
            ast::Expr::LetExpr(_) => {
                self.error(range, "expected expression, found `let` statement");
                Expr::Missing
            }
            ast::Expr::MacroExpr(m) => return self.lower_macro_expr(m, range),
            ast::Expr::MatchExpr(m) => self.lower_match(m),
            ast::Expr::MethodCallExpr(call) => {
                let generics = call.generic_arg_list().map(|list| {
                    let args = with_macro_types(|| {
                        self.expand_types_in(list.syntax());
                        lower_generic_args(list, &mut self.diagnostics)
                    });
                    args.reject_bindings(&mut self.diagnostics);
                    args
                });
                let receiver = self.lower_opt(call.receiver(), syntax);
                let args = match call.arg_list() {
                    Some(list) => self.lower_expr_list(list.args()),
                    None => SliceId::default(),
                };
                match call.name_ref() {
                    Some(name) => {
                        let method = Symbol::intern(name.text());
                        let call = Expr::MethodCall {
                            receiver,
                            method,
                            args,
                        };
                        let id = self.alloc_expr(call, range);
                        self.source_map
                            .editions
                            .insert(id, self.syntax_edition(name.syntax()));
                        let name_range = name.syntax().text_range();
                        self.source_map.expr_fields.insert(id, [name_range]);
                        if let Some(generics) = generics {
                            let item = self.segment_args(name_range, &generics);
                            let generics = PathGenerics {
                                item: Some(item),
                                ..PathGenerics::default()
                            };
                            self.generic_args.insert(id, generics);
                        }
                        return id;
                    }
                    None => Expr::Missing,
                }
            }
            ast::Expr::RangeExpr(r) => return self.lower_range(r),
            ast::Expr::RecordExpr(record) => return self.lower_record(record),
            ast::Expr::RefExpr(r) => {
                let expr = self.lower_opt(r.expr(), syntax);
                match r.ident_token() {
                    // `&raw const place`, `&raw mut place`.
                    Some(raw) if raw.text() == "raw" => Expr::RawRef {
                        mutable: r.mut_token().is_some(),
                        expr,
                    },
                    Some(ident) => {
                        let keyword = if r.mut_token().is_some() {
                            "mut"
                        } else {
                            "const"
                        };
                        self.error(
                            ident.text_range(),
                            format!(
                                "expected one of `!`, `.`, `::`, `;`, `?`, `{{`, `}}`, or an operator, found keyword `{keyword}`"
                            ),
                        );
                        Expr::Missing
                    }
                    None => Expr::Ref {
                        mutable: r.mut_token().is_some(),
                        expr,
                    },
                }
            }
            ast::Expr::TryExpr(t) => {
                let expr = self.lower_opt(t.expr(), syntax);
                let id = self.alloc_expr(Expr::Try { expr }, range);
                if let Some(question) = t.question_token() {
                    self.source_map.ops.insert(id, question.text_range());
                }
                return id;
            }
            ast::Expr::UnderscoreExpr(_) => {
                self.unsupported_expr(range, "destructuring assignments")
            }
        };
        self.alloc_expr(hir, range)
    }

    /// Evaluate and destructure the complete RHS before evaluating assignees.
    /// Tuple and array annotations fix the value's shape before pattern binding.
    fn lower_destructuring_assignment(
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
                            len: crate::ArrayLen {
                                kind: crate::ArrayLenKind::Lit {
                                    value: fields.len() as u128,
                                    suffix: None,
                                },
                                range,
                            },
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
                            ctx.error(base.syntax().text_range(), "invalid left-hand side of assignment");
                        }
                        for field in list.fields() {
                            if !crate::item_tree::item_enabled(field.syntax(), &mut ctx.diagnostics) {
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

    /// A type written in the body, whose array lengths may not name
    /// locals (E0435), as a repeat expression's count may not.
    fn lower_body_type(&mut self, ty: Option<ast::Type<'_>>) -> TypeRef {
        let mut ty = with_macro_types(|| {
            if let Some(ty) = ty {
                self.expand_types_in(ty.syntax());
            }
            lower_type(ty, &mut self.diagnostics)
        });
        self.check_type_lens(&mut ty);
        ty
    }

    // Type arguments see the same block imports and textual macros as the
    // expression or pattern containing the path.
    fn lower_body_path(&mut self, path: ast::Path<'_>) -> Option<Path> {
        with_macro_types(|| {
            self.expand_types_in(path.syntax());
            lower_generic_path(path, &mut self.diagnostics)
        })
    }

    fn check_type_lens(&mut self, ty: &mut TypeRef) {
        match ty {
            TypeRef::Array { elem, len } => {
                self.check_type_lens(elem);
                if self.check_repeat_count(len) {
                    len.kind = crate::ArrayLenKind::Error;
                }
            }
            TypeRef::Tuple(fields) => fields.iter_mut().for_each(|f| self.check_type_lens(f)),
            TypeRef::Ptr { pointee, .. }
            | TypeRef::Ref { pointee, .. }
            | TypeRef::Slice(pointee) => self.check_type_lens(pointee),
            TypeRef::FnPtr { params, ret, .. } => {
                params.iter_mut().for_each(|p| self.check_type_lens(p));
                self.check_type_lens(ret);
            }
            _ => {}
        }
    }

    fn lower_call_args(&mut self, call: ast::CallExpr<'_>, callee: ExprId) -> SliceId<ExprId> {
        // rustc rewrites direct path calls only, before inference. An explicit
        // turbofish selects the modern signature. Function values and pointers
        // never use the legacy convention.
        if matches!(call.expr(), Some(ast::Expr::PathExpr(_)))
            && let Expr::Path(Res::Function(function)) = self.exprs[callee]
            && !self.items.functions[function]
                .legacy_const_generics
                .is_empty()
            && self
                .generic_args
                .get(callee)
                .and_then(|g| g.item.as_ref())
                .is_none()
        {
            let function = &self.items.functions[function];
            let positions = function.legacy_const_generics.clone();
            let source_args: Vec<_> = call
                .arg_list()
                .into_iter()
                .flat_map(|list| list.args())
                .filter(|expr| crate::item_tree::item_enabled(expr.syntax(), &mut self.diagnostics))
                .collect();
            let legacy = source_args.len() == function.params.len() + positions.len();
            if legacy {
                let mut range = source_args[positions[0] as usize].syntax().text_range();
                let mut types = Vec::with_capacity(positions.len());
                for &position in &positions {
                    let constant = source_args[position as usize];
                    let value = self.lower_legacy_const_arg(constant);
                    let at = constant.syntax().text_range();
                    let ty = self.alloc_type(TypeRef::Const(value));
                    self.source_map.types.insert(ty, at);
                    types.push(ty);
                    range =
                        TextRange::new(range.start().min(at.start()), range.end().max(at.end()));
                }
                let segment = self.source_map.exprs[callee];
                self.generic_args.insert(
                    callee,
                    PathGenerics {
                        item: Some(SegmentArgs {
                            segment,
                            range,
                            lifetimes: Box::new([]),
                            types: types.into_boxed_slice(),
                        }),
                        ..PathGenerics::default()
                    },
                );
            }
            let start = self.expr_scratch.len();
            for (i, arg) in source_args.into_iter().enumerate() {
                if legacy && positions.contains(&(i as u32)) {
                    continue;
                }
                let arg = self.lower_expr(arg);
                self.expr_scratch.push(arg);
            }
            return self.lists.alloc(self.expr_scratch.drain(start..));
        }
        match call.arg_list() {
            Some(list) => self.lower_expr_list(list.args()),
            None => SliceId::default(),
        }
    }

    /// Constants accepted by the legacy intrinsic convention. Do not
    /// lower these as runtime expressions: even a rejected side effect must
    /// never become an argument evaluated by MIR.
    fn lower_legacy_const_arg(&mut self, expr: ast::Expr<'_>) -> crate::ArrayLen {
        use crate::ArrayLenKind;
        let range = expr.syntax().text_range();
        let root = crate::item_tree::const_expr_root(expr);
        // These nodes bypass normal expression lowering, so retain its
        // diagnostics for attributes, including inside parentheses.
        for node in expr.syntax().descendants() {
            if ast::Expr::cast(node).is_some() {
                self.check_attrs(node);
            }
        }
        if let Some(file) = self
            .expansion_file
            .or_else(|| self.place.map(|place| place.file))
            && self
                .items
                .anon_consts
                .contains_key(&(file, root.syntax().id()))
        {
            return crate::ArrayLen {
                kind: ArrayLenKind::Anon(file, root.syntax().id()),
                range,
            };
        }
        let kind = match root {
            ast::Expr::Literal(literal)
                if matches!(
                    literal.kind(),
                    Some(LiteralKind::Int | LiteralKind::Bool(_) | LiteralKind::Char)
                ) =>
            {
                return crate::item_tree::lower_const_arg(Some(root), range, &mut self.diagnostics);
            }
            ast::Expr::PathExpr(path) => match self.resolve_path(path.path(), range, None).0 {
                Res::Const(konst) => ArrayLenKind::Const(konst),
                Res::ConstParam(name) => ArrayLenKind::Path(Path::single(name)),
                Res::Local(_) | Res::Static(_) => {
                    self.error(range, "attempt to use a non-constant value in a constant");
                    ArrayLenKind::Error
                }
                Res::Err => ArrayLenKind::Error,
                _ => {
                    self.unsupported(
                        range,
                        "legacy const arguments other than literals and constants",
                    );
                    ArrayLenKind::Error
                }
            },
            ast::Expr::PrefixExpr(prefix) if prefix.op_kind() == Some(ast::UnaryOp::Neg) => {
                match prefix.expr().map(crate::item_tree::const_expr_root) {
                    Some(ast::Expr::Literal(literal))
                        if literal.kind() == Some(LiteralKind::Int) =>
                    {
                        match literal.value().map(|t| parse_int(t.text())) {
                            Some(Ok(Literal::Int { value, suffix })) => {
                                ArrayLenKind::NegLit { value, suffix }
                            }
                            Some(Err(message)) => {
                                self.error(range, message);
                                ArrayLenKind::Error
                            }
                            _ => ArrayLenKind::Error,
                        }
                    }
                    _ => {
                        self.unsupported(
                            range,
                            "legacy const unary expressions other than negative integer literals",
                        );
                        ArrayLenKind::Error
                    }
                }
            }
            _ => {
                self.unsupported(
                    range,
                    "legacy const expressions other than literals and constant paths",
                );
                ArrayLenKind::Error
            }
        };
        crate::ArrayLen { kind, range }
    }

    /// An inline constant (`const { .. }`, its expressions from
    /// `expr_start` on) may not name the locals around it, those before
    /// `binding_start`, as rustc's anonymous constants cannot (E0435).
    fn check_const_block_locals(&mut self, expr_start: usize, binding_start: usize) {
        let ids: Vec<ExprId> = self
            .exprs
            .iter()
            .skip(expr_start)
            .filter_map(|(id, e)| match e {
                Expr::Path(Res::Local(b)) if b.index() < binding_start => Some(id),
                _ => None,
            })
            .collect();
        for id in ids {
            let range = self.source_map.exprs.get(id).copied().unwrap_or_default();
            self.error(range, "attempt to use a non-constant value in a constant");
            self.exprs[id] = Expr::Path(Res::Err);
        }
    }

    /// A repeat expression's count may not name a local, as rustc's
    /// anonymous constants cannot (E0435): whether it does.
    fn check_repeat_count(&mut self, count: &crate::ArrayLen) -> bool {
        if let crate::ArrayLenKind::Path(path) = &count.kind
            && let Some(name) = path.as_name()
            && self.lookup_local(name, 0).is_some()
        {
            self.error(
                count.range,
                "attempt to use a non-constant value in a constant",
            );
            return true;
        }
        false
    }

    /// A range, as rustc lowers it: `a..b` is `Range { start: a, end: b }`,
    /// `a..=b` is `RangeInclusive::new(a, b)`, and so on, with `core`'s
    /// range structs.
    fn lower_range(&mut self, r: ast::RangeExpr<'_>) -> ExprId {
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
            (_, None, true) => {
                self.error(range, "inclusive range with no end");
                return self.alloc_expr(Expr::Missing, range);
            }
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

    fn unsupported_expr_id(&mut self, range: TextRange, what: &str) -> ExprId {
        let expr = self.unsupported_expr(range, what);
        self.alloc_expr(expr, range)
    }

    /// `S { a: 1, b, ..base }`
    fn lower_record(&mut self, record: ast::RecordExpr<'_>) -> ExprId {
        let range = record.syntax().text_range();
        let path = record.path().and_then(|p| self.lower_body_path(p));
        if let Some(path) = &path {
            path.reject_bindings(&mut self.diagnostics);
        }
        let path_range = record.path().map_or(range, |p| p.syntax().text_range());
        let target = path
            .as_ref()
            .and_then(|path| self.record_target(path, path_range));
        let fields_start = self.field_scratch.len();
        let ranges_start = self.field_range_scratch.len();
        let mut spread = None;
        if let Some(list) = record.record_expr_field_list() {
            for field in list.fields() {
                if !crate::item_tree::item_enabled(field.syntax(), &mut self.diagnostics) {
                    continue;
                }
                check_attrs(field.attrs(), &mut self.diagnostics);
                let Some(name) = field.name_ref() else {
                    continue;
                };
                let name_range = name.syntax().text_range();
                let symbol = Symbol::intern(name.text());
                let expr = match field.expr() {
                    Some(expr) => self.lower_expr(expr),
                    // `S { a }` is `S { a: a }`.
                    None => {
                        self.path_ctxt = name.syntax().ctxt();
                        let res = self.resolve_name(symbol, name_range);
                        self.alloc_expr(Expr::Path(res), name_range)
                    }
                };
                self.field_scratch.push((symbol, expr));
                self.field_range_scratch.push(name_range);
            }
            if list.dot2_token().is_some() {
                match list.spread() {
                    Some(base) => spread = Some(self.lower_expr(base)),
                    None => self.unsupported(range, "default field values"),
                }
            }
        }
        let Some(target) = target else {
            self.field_scratch.truncate(fields_start);
            self.field_range_scratch.truncate(ranges_start);
            return self.alloc_expr(Expr::Missing, range);
        };
        let id = alloc_expr!(
            self,
            Expr::Record {
                target,
                fields: self.lists.alloc(self.field_scratch.drain(fields_start..)),
                spread,
            },
            range,
        );
        self.source_map
            .expr_fields
            .insert(id, self.field_range_scratch.drain(ranges_start..));
        if let Some(path) = record.path() {
            self.source_map.paths.insert(id, path.syntax().text_range());
        }
        if let (Some(path), RecordTarget::Nominal(strukt, _)) = (path, target) {
            let is_enum = self.items.structs[strukt].is_enum();
            if let Some(generics) = self.variant_generics(&path, path_range, is_enum) {
                self.generic_args.insert(id, generics);
            }
        }
        id
    }

    fn record_target(&mut self, path: &Path, range: TextRange) -> Option<RecordTarget> {
        if path.anchor == PathAnchor::Plain
            && path.qself.is_none()
            && let &[prefix, name] = path.segments.as_ref()
        {
            let associated = if prefix == kw::SelfUpper {
                let trait_owner = match self.owner {
                    Some(Owner::Trait(_)) => true,
                    Some(Owner::Impl(imp)) => self.items.impls[imp].trait_.is_some(),
                    None => false,
                };
                trait_owner
                    && !self
                        .self_struct()
                        .is_some_and(|id| self.items.structs[id].variant_named(name).is_some())
                    && (self.self_associated_struct(name).is_none()
                        || self.owner.and_then(Owner::as_impl).is_some_and(|imp| {
                            self.items.impls[imp]
                                .types
                                .iter()
                                .any(|ty| ty.name == name && !ty.generics.lifetimes.is_empty())
                        }))
            } else {
                self.generics.contains(&prefix)
            };
            if associated {
                let ty = self.alloc_type(TypeRef::Path(path.clone()));
                self.source_map.types.insert(ty, range);
                return Some(RecordTarget::Associated(ty));
            }
        }
        if let Ok(Resolved::Def(Def::TypeAlias(alias))) =
            self.items.resolve(self.module, path, Ns::Types)
            && matches!(&self.items.type_aliases[alias].ty,
                TypeRef::Path(rhs) if rhs.qself.as_ref().is_some_and(|q| q.trait_.is_some()))
        {
            // The alias expands to an associated type, so selecting its
            // struct requires the compiler's trait and type arguments.
            let ty = self.alloc_type(TypeRef::Path(path.clone()));
            self.source_map.types.insert(ty, range);
            return Some(RecordTarget::Associated(ty));
        }
        self.resolve_struct_path(path, range, true)
            .map(|(strukt, variant)| RecordTarget::Nominal(strukt, variant))
    }

    /// The generic arguments of a path to a struct, or to a variant if
    /// `is_enum`, which may follow the enum (`E::<T>::A`) or the variant
    /// (`E::A::<T>`). `Self` has none of its own.
    fn variant_generics(
        &mut self,
        path: &Path,
        range: TextRange,
        is_enum: bool,
    ) -> Option<PathGenerics> {
        let last = path.segments.len() - 1;
        let is_self = |i: usize| {
            path.anchor == PathAnchor::Plain && path.segments.get(i) == Some(&kw::SelfUpper)
        };
        let (item, ty) = match (is_enum, last) {
            (true, 0) => (Some(0), None),
            (true, _) => (Some(last), Some(last - 1)),
            (false, _) => (Some(last), None),
        };
        let self_type = match (is_enum, last) {
            (true, 0) => false,
            (true, _) => is_self(last - 1),
            (false, _) => is_self(last),
        };
        let item = item.filter(|&i| !is_self(i));
        let ty = ty.filter(|&i| !is_self(i));
        // A type alias for the struct or enum: its arguments are the
        // alias's.
        let alias_len = match (is_enum, last) {
            (true, 0) => None,
            (true, _) => Some(last),
            (false, _) => Some(last + 1),
        };
        if let Some(len) = alias_len
            && let Some(alias) = self.alias_prefix(path, len, range)
        {
            // The alias's own arguments are in its type.
            let (item, ty) = if is_enum {
                (item, Some(len - 1))
            } else {
                (Some(len - 1), None)
            };
            let mut generics = self
                .path_generics(path, range, item, ty, Res::Err)
                .unwrap_or_default();
            if is_enum {
                generics.ty = None;
            } else {
                generics.item = None;
            }
            generics.alias = Some(alias);
            return Some(generics);
        }
        let mut generics = self.path_generics(path, range, item, ty, Res::Err);
        if self_type {
            generics.get_or_insert_default().self_type = true;
        }
        generics
    }

    /// Resolves a concrete associated record constructor in its impl scope.
    fn self_associated_struct(&self, name: Symbol) -> Option<StructId> {
        let imp = &self.items.impls[self.owner?.as_impl()?];
        let ty = &imp.types.iter().find(|ty| ty.name == name)?.ty;
        let TypeRef::Path(path) = ty else { return None };
        if path.as_name() == Some(kw::SelfUpper) {
            return self.self_struct();
        }
        let target = match self.items.resolve(imp.module, path, Ns::Types) {
            Ok(Resolved::Def(Def::Struct(id)))
            | Err(ResolveError::Private {
                resolved: Resolved::Def(Def::Struct(id)),
                ..
            }) => Some(ImplTarget::Struct(id)),
            Ok(Resolved::Def(Def::TypeAlias(id)))
            | Err(ResolveError::Private {
                resolved: Resolved::Def(Def::TypeAlias(id)),
                ..
            }) => self.items.alias_target(id),
            _ => None,
        };
        match target {
            Some(ImplTarget::Struct(id)) => Some(id),
            _ => None,
        }
    }

    /// If the first `len` segments of `path` name a type alias, a type of
    /// the body for them, with the alias's generic arguments.
    fn alias_prefix(&mut self, path: &Path, len: usize, range: TextRange) -> Option<TypeRefId> {
        if path.qself.is_some() || len == 0 || len > path.segments.len() {
            return None;
        }
        let prefix = Path {
            segments: path.segments[..len].into(),
            ranges: path.ranges[..len.min(path.ranges.len())].into(),
            args: path.args[..len.min(path.args.len())].into(),
            ..path.clone()
        };
        let associated = prefix.anchor == PathAnchor::Plain
            && prefix.segments.len() == 2
            && prefix.segments[0] == kw::SelfUpper
            && self.self_associated_struct(prefix.segments[1]).is_some();
        if !associated {
            let resolved = match self.items.resolve(self.module, &prefix, Ns::Types) {
                Ok(resolved) | Err(ResolveError::Private { resolved, .. }) => resolved,
                Err(_) => return None,
            };
            if !matches!(resolved, Resolved::Def(Def::TypeAlias(_))) {
                return None;
            }
        }
        let ty_range = TextRange::new(
            range.start(),
            path.range(len - 1, range).end().max(range.start()),
        );
        let ty = self.alloc_type(TypeRef::Path(prefix));
        self.source_map.types.insert(ty, ty_range);
        Some(ty)
    }

    /// The struct or variant a path in a pattern names, and the path.
    fn resolve_struct(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        record: bool,
    ) -> Option<(StructId, u32, Path)> {
        let range = path.map_or(range, |p| p.syntax().text_range());
        let path = path.and_then(|p| self.lower_body_path(p))?;
        path.reject_bindings(&mut self.diagnostics);
        let (strukt, variant) = self.resolve_struct_path(&path, range, record)?;
        Some((strukt, variant, path))
    }

    fn resolve_pattern_variant(
        &mut self,
        node: Option<ast::Path<'_>>,
        record: bool,
    ) -> Option<(PatternVariant, Path)> {
        let node = node?;
        let range = node.syntax().text_range();
        let path = self.lower_body_path(node)?;
        path.reject_bindings(&mut self.diagnostics);
        if let Ok(Resolved::TypeRelative(last)) = self.items.resolve(self.module, &path, Ns::Values)
            && last + 1 == path.segments.len()
            && let Some(owner) = self.alias_prefix(&path, last, range)
        {
            if let Some(args) = path.args(last) {
                self.error(args.range, "generic arguments are not allowed on this variant");
            }
            let name = path.segments[last];
            return Some((PatternVariant::Projected(owner, name), path));
        }
        let (strukt, variant) = self.resolve_struct_path(&path, range, record)?;
        Some((PatternVariant::Nominal(strukt, variant), path))
    }

    /// The struct, or the enum and variant, a path in a struct
    /// expression or pattern (with braces if `record`) names.
    fn resolve_struct_path(
        &mut self,
        path: &Path,
        range: TextRange,
        record: bool,
    ) -> Option<(StructId, u32)> {
        let found = self.resolve_struct_or_enum(path, range, record)?;
        match found {
            Ok(variant) => Some(variant),
            Err(e) => {
                let message = format!(
                    "expected struct, variant or union type, found enum `{}`",
                    if path.as_name() == Some(kw::SelfUpper) {
                        kw::SelfUpper
                    } else {
                        self.items.structs[e].name
                    }
                );
                self.error(range, message);
                None
            }
        }
    }

    /// What a struct path names: a struct or variant, or an enum (`Err`).
    fn resolve_struct_or_enum(
        &mut self,
        path: &Path,
        range: TextRange,
        record: bool,
    ) -> Option<Result<(StructId, u32), StructId>> {
        let found = |items: &ItemTree, strukt: StructId| {
            if items.structs[strukt].is_enum() {
                Err(strukt)
            } else {
                Ok((strukt, 0))
            }
        };
        // `Self::A`: a variant of the enum this block is for.
        if path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && path.segments[0] == kw::SelfUpper
            && self.in_impl
        {
            let name = path.segments[1];
            if record
                && !self
                    .self_struct()
                    .is_some_and(|id| self.items.structs[id].variant_named(name).is_some())
                && let Some(id) = self.self_associated_struct(name)
            {
                return Some(found(self.items, id));
            }
            let e = self.self_struct()?;
            return match self.items.structs[e].variant_named(name) {
                Some(v) => Some(Ok((e, v))),
                None => {
                    self.no_variant(e, name, path.range(1, range), record);
                    None
                }
            };
        }
        // `E::Z`, where `E` has no variant `Z`.
        if path.segments.len() >= 2 {
            let last = path.segments.len() - 1;
            let prefix = Path {
                segments: path.segments[..last].into(),
                ranges: path.ranges[..last.min(path.ranges.len())].into(),
                args: path.args[..last.min(path.args.len())].into(),
                ..path.clone()
            };
            let prefix_struct = match self.items.resolve(self.module, &prefix, Ns::Types) {
                Ok(Resolved::Def(Def::Struct(e))) => Some(e),
                Ok(Resolved::Def(Def::TypeAlias(a))) => match self.items.alias_target(a) {
                    Some(ImplTarget::Struct(e)) => Some(e),
                    _ => None,
                },
                _ => None,
            };
            if let Some(e) = prefix_struct
                && self.items.structs[e].is_enum()
                && self.items.structs[e]
                    .variant_named(path.segments[last])
                    .is_none()
            {
                self.no_variant(e, path.segments[last], path.range(last, range), record);
                return None;
            }
        }
        // An unqualified tuple constructor is in the value namespace. A
        // generic type parameter with the same name cannot shadow it.
        if path.anchor == PathAnchor::Plain
            && (record || path.segments.len() > 1)
            && self.generics.contains(&path.segments[0])
        {
            let message = match path.segments.len() {
                1 => format!(
                    "expected struct, variant or union type, found type parameter `{}`",
                    path.segments[0]
                ),
                _ => "ambiguous associated type".to_owned(),
            };
            self.error(range, message);
            return None;
        }
        if path.as_name() == Some(kw::SelfUpper) {
            if !self.in_impl {
                self.error(
                    range,
                    "cannot find struct, variant or union type `Self` in this scope",
                );
            }
            return self.self_struct().map(|s| found(self.items, s));
        }
        let mut resolved = self.items.resolve(
            self.module,
            path,
            if record { Ns::Types } else { Ns::Values },
        );
        // Keep diagnostics for type-only names, without bypassing a private
        // tuple constructor or replacing a value binding with a type binding.
        if !record && matches!(resolved, Err(ResolveError::NotFound { .. })) {
            match self.items.resolve(self.module, path, Ns::Types) {
                Ok(ty @ Resolved::Def(Def::TypeAlias(_))) => resolved = Ok(ty),
                Ok(ty @ Resolved::Def(Def::Struct(id)))
                    if self.items.structs[id].kind == StructKind::Record =>
                {
                    resolved = Ok(ty)
                }
                Ok(ty @ Resolved::Def(Def::Variant(id, variant)))
                    if self.items.structs[id].variant(variant).kind == StructKind::Record =>
                {
                    resolved = Ok(ty)
                }
                _ => {}
            }
        }
        match self.reported(resolved, path, range) {
            Ok(Resolved::Def(Def::Struct(strukt))) => Some(found(self.items, strukt)),
            Ok(Resolved::Def(Def::Variant(e, v))) => Some(Ok((e, v))),
            // A struct with braces may be named through an alias, a tuple
            // or unit struct's constructor may not.
            Ok(Resolved::Def(Def::TypeAlias(a))) if record => match self.items.alias_target(a) {
                Some(ImplTarget::Struct(strukt)) => Some(found(self.items, strukt)),
                _ => {
                    let last = path.segments.len() - 1;
                    let message = format!(
                        "expected struct, variant or union type, found type alias `{}`",
                        path.segments[last]
                    );
                    self.error(path.range(last, range), message);
                    None
                }
            },
            Ok(Resolved::Def(Def::Module(m))) => {
                let last = path.segments.len() - 1;
                let message = format!(
                    "expected struct, variant or union type, found module `{}`",
                    self.items.modules[m].name
                );
                self.error(path.range(last, range), message);
                None
            }
            Err(e @ ResolveError::Failed { .. }) => {
                let ResolveError::Failed { message, .. } = &e else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                None
            }
            Ok(Resolved::Def(Def::TypeAlias(_))) => {
                let last = path.segments.len() - 1;
                let message = format!(
                    "cannot find tuple struct or tuple variant `{}` in this scope",
                    path.segments[last]
                );
                self.error(path.range(last, range), message);
                None
            }
            // A name whose import failed, which was reported there.
            Err(ResolveError::Reported) => None,
            result => {
                let segment = match &result {
                    Err(e) => e.segment(),
                    Ok(_) => path.segments.len() - 1,
                };
                let place = match result {
                    Err(ResolveError::NotFound {
                        module: Some(module),
                        ..
                    }) => self.items.in_module(module),
                    _ => "this scope".to_owned(),
                };
                let name = path.segments[segment];
                self.error(
                    path.range(segment, range),
                    format!("cannot find struct, variant or union type `{name}` in {place}"),
                );
                None
            }
        }
    }

    /// Reports that `strukt`, an enum `Self` or a path names, has no
    /// variant `name`, as rustc does for a path with braces after it
    /// (`record`) or without.
    fn no_variant(&mut self, strukt: StructId, name: Symbol, at: TextRange, record: bool) {
        let data = &self.items.structs[strukt];
        let what = if data.is_enum() { "enum" } else { "struct" };
        let message = if record {
            format!("no variant named `{name}` found for {what} `{}`", data.name)
        } else {
            format!(
                "no variant, associated function, or constant named `{name}` found for {what} `{}` in the current scope",
                data.name
            )
        };
        self.error(at, message);
    }

    fn unsupported_expr(&mut self, range: TextRange, what: &str) -> Expr {
        self.unsupported(range, what);
        Expr::Missing
    }

    /// An expression-list element may disappear after nested macro expansion.
    /// Only that root inherits the list's permission; required operands do not.
    fn lower_elidable_expr(&mut self, expr: ast::Expr<'_>) -> Option<ExprId> {
        if !crate::item_tree::item_enabled(expr.syntax(), &mut self.diagnostics) {
            return None;
        }
        let syntax = expr.syntax();
        if let Some(inner) = crate::item_tree::invisible_expr(syntax) {
            self.check_attrs(syntax);
            return self.lower_elidable_expr(inner);
        }
        let previous = self
            .elidable_expansion_root
            .replace((syntax.tree() as *const SyntaxTree, syntax.id()));
        let result = if let ast::Expr::MacroExpr(call) = expr {
            self.check_attrs(syntax);
            self.lower_macro_expr_optional(call, syntax.text_range(), true)
        } else {
            Some(self.lower_expr(expr))
        };
        self.elidable_expansion_root = previous;
        result
    }

    fn lower_expr_list<'t>(
        &mut self,
        exprs: impl IntoIterator<Item = ast::Expr<'t>>,
    ) -> SliceId<ExprId> {
        let start = self.expr_scratch.len();
        for expr in exprs {
            if let Some(expr) = self.lower_elidable_expr(expr) {
                self.expr_scratch.push(expr);
            }
        }
        self.lists.alloc(self.expr_scratch.drain(start..))
    }

    fn lower_opt_block(
        &mut self,
        block: Option<ast::BlockExpr<'_>>,
        parent: SyntaxNode<'_>,
    ) -> ExprId {
        match block {
            Some(block) => self.lower_block(block),
            None => self.alloc_expr(Expr::Missing, parent.text_range()),
        }
    }

    fn coroutine_call(&mut self, lang: &str, value: ExprId, range: TextRange) -> ExprId {
        let Some(&function) = self.items.lang_fns.get(&Symbol::intern(lang)) else {
            self.error(range, "missing coroutine runtime operation");
            return self.alloc_expr(Expr::Missing, range);
        };
        let callee = self.alloc_expr(Expr::Path(Res::Function(function)), range);
        let args = self.lists.alloc([value]);
        self.alloc_expr(Expr::Call { callee, args }, range)
    }

    fn async_parameter_bindings(&mut self, params: &mut [PatId], range: TextRange) -> Vec<Stmt> {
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

    fn lower_async_function(&mut self, block: ast::BlockExpr<'_>, params: &mut [PatId]) -> ExprId {
        let range = block.syntax().text_range();
        let statements = self.async_parameter_bindings(params, range);
        let saved_async = std::mem::replace(&mut self.in_async, true);
        let saved_closure = std::mem::replace(&mut self.in_closure, true);
        let body = self.lower_block_inner(block);
        self.in_async = saved_async;
        self.in_closure = saved_closure;
        self.async_future(statements, body, None, None, range)
    }

    fn async_future(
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

    fn lower_variadic_function(&mut self, block: ast::BlockExpr<'_>, param: ast::Param<'_>) -> ExprId {
        let range = param.syntax().text_range();
        let start = self.items.lang_fns[&Symbol::intern("va_start")];
        // The compiler-owned local ties the cursor to this invocation. Its
        // borrow prevents returning the cursor or otherwise letting it escape.
        let scope = self.bindings.alloc(Binding {
            name: Symbol::intern("__va_scope"),
            mutable: true,
            by_ref: None,
        });
        let scope_pat = self.alloc_pat(Pat::Bind { binding: scope, sub: None }, range);
        let empty = self.lists.alloc([]);
        let scope_init = self.alloc_expr(Expr::Tuple(empty), range);
        let local = self.alloc_expr(Expr::Path(Res::Local(scope)), range);
        let lifetime = self.alloc_expr(Expr::Ref { mutable: true, expr: local }, range);
        let callee = self.alloc_expr(Expr::Path(Res::Function(start)), range);
        let args = self.lists.alloc([lifetime]);
        let call = self.alloc_expr(Expr::Call { callee, args }, range);
        let stmts = self.lists.alloc([]);
        let init = self.alloc_expr(Expr::Block { stmts, tail: Some(call), is_unsafe: true }, range);
        let checkpoint = self.scopes.len();
        let pat = self.lower_top_pat(param.pat(), param.syntax(), PatSite::Let);
        let duplicates: Vec<_> = self.scopes.names_shadowing(0, checkpoint).collect();
        for name in duplicates {
            self.error(
                range,
                format!("identifier `{name}` is bound more than once in this parameter list"),
            );
        }
        let body = self.lower_block(block);
        let stmts = self.lists.alloc([
            Stmt::Let { pat: scope_pat, ty: None, init: Some(scope_init), else_branch: None },
            Stmt::Let { pat, ty: None, init: Some(init), else_branch: None },
        ]);
        self.alloc_expr(Expr::Block { stmts, tail: Some(body), is_unsafe: false }, range)
    }

    fn lower_block(&mut self, block: ast::BlockExpr<'_>) -> ExprId {
        if block.async_token().is_some() {
            let range = block.syntax().text_range();
            let scope = self.scopes.len();
            let loops = std::mem::take(&mut self.loops);
            let in_closure = std::mem::replace(&mut self.in_closure, true);
            let in_async = std::mem::replace(&mut self.in_async, true);
            let body = self.lower_block_inner(block);
            self.scopes.truncate(scope);
            self.loops = loops;
            self.in_closure = in_closure;
            self.in_async = in_async;
            let params = self.lists.alloc([]);
            let param_types = self.lists.alloc([]);
            let closure = self.alloc_expr(
                Expr::Closure {
                    params,
                    param_types,
                    ret: None,
                    body,
                    is_move: block.move_token().is_some(),
                    is_async: true,
                },
                range,
            );
            return self.coroutine_call("coroutine_new", closure, range);
        }
        self.lower_block_inner(block)
    }

    fn lower_block_inner(&mut self, block: ast::BlockExpr<'_>) -> ExprId {
        let syntax = block.syntax();
        for attr in block.attrs() {
            if attr.bang_token().is_some()
                && syntax.parent().is_some_and(|p| {
                    !matches!(
                        p.kind(),
                        SyntaxKind::FN
                            | SyntaxKind::BLOCK_EXPR
                            | SyntaxKind::EXPR_STMT
                            | SyntaxKind::MACRO_STMTS
                    )
                })
            {
                self.error(
                    attr.syntax().text_range(),
                    "an inner attribute is not permitted in this context",
                );
            }
        }
        self.check_attrs(syntax);
        // Reserve the target before lowering its body, just as for loops.
        let target = self.loop_label(block.label()).map(|label| {
            let id = self.alloc_expr(Expr::Missing, syntax.text_range());
            self.loops.push((Some(label), id, true));
            id
        });
        if block.async_token().is_none()
            && let Some(token) = block.move_token()
        {
            self.unsupported(token.text_range(), "`move` blocks");
        }
        let is_const = block.const_token().is_some() && block.async_token().is_none();
        let (expr_start, binding_start) = (self.exprs.len(), self.bindings.len());
        let scope = self.scopes.len();
        // A block with items is a module of its own, where its names
        // are resolved.
        let outer_module = self.module;
        let file = self.syntax_file(syntax);
        if let Some(&module) =
            file.and_then(|file| self.items.block_modules.get(&(file, syntax.id())))
        {
            self.module = module;
        }
        let item_scopes = self.item_scopes.len();
        if self.module != outer_module {
            self.item_scopes.push((self.module, scope));
        }
        let macros = self.local_macros.len();
        let stmts_start = self.stmt_scratch.len();
        let outer_tail = std::mem::replace(&mut self.macro_tail_is_expr, false);
        let tail = self.lower_stmts(syntax, block.tail_expr(), true).tail();
        self.macro_tail_is_expr = outer_tail;
        self.local_macros.truncate(macros);
        self.item_scopes.truncate(item_scopes);
        self.scopes.truncate(scope);
        let module = std::mem::replace(&mut self.module, outer_module);
        let id = alloc_expr!(
            self,
            Expr::Block {
                stmts: self.lists.alloc(self.stmt_scratch.drain(stmts_start..)),
                tail,
                is_unsafe: block.unsafe_token().is_some(),
            },
            syntax.text_range(),
        );
        self.source_map
            .editions
            .insert(id, self.syntax_edition(syntax));
        if is_const {
            self.const_blocks.insert(id, ());
            self.check_const_block_locals(expr_start, binding_start);
        }
        if module != outer_module {
            self.block_modules.insert(id, module);
        }
        if let Some(target) = target {
            self.loops.pop();
            self.exprs[target] = Expr::Loop {
                body: id,
                source: LoopSource::Block,
            };
            return target;
        }
        id
    }

    /// A block's statements, into `stmts`, and its tail expression: those
    /// of a macro call in statement position are lowered in their place.
    fn lower_stmts<'t>(
        &mut self,
        syntax: SyntaxNode<'t>,
        tail: Option<ast::Expr<'t>>,
        tail_requires_expression: bool,
    ) -> StmtExpansion {
        // Cfg removal precedes tail selection. Keep items and bare `;`
        // tokens as barriers, even though neither produces a HIR statement.
        let mut enabled = Vec::new();
        for child in syntax.children_with_tokens() {
            let node = match child {
                SyntaxElement::Token(token) => {
                    if token.kind() == flux_syntax::T![;] {
                        enabled.push(None);
                    }
                    continue;
                }
                SyntaxElement::Node(node) => node,
            };
            let Some(stmt) = ast::Stmt::cast(node) else {
                continue;
            };
            if !crate::item_tree::item_enabled(node, &mut self.diagnostics) {
                continue;
            }
            if let ast::Stmt::ExprStmt(stmt) = stmt
                && let Some(expr) = stmt.expr()
                && !crate::item_tree::item_enabled(expr.syntax(), &mut self.diagnostics)
            {
                continue;
            }
            enabled.push(Some(stmt));
        }
        let mut tail =
            tail.filter(|e| crate::item_tree::item_enabled(e.syntax(), &mut self.diagnostics));
        if tail.is_none()
            && let Some(Some(ast::Stmt::ExprStmt(stmt))) = enabled.last()
            && stmt.semicolon_token().is_none()
            && let Some(expr) = stmt.expr()
        {
            check_attrs(stmt.attrs(), &mut self.diagnostics);
            tail = Some(expr);
            enabled.pop();
        }
        let mut result = StmtExpansion::Empty;
        for stmt in enabled {
            let Some(stmt) = stmt else {
                self.merge_stmt_expansion(
                    &mut result,
                    StmtExpansion::Unit,
                    self.stmt_scratch.len(),
                );
                continue;
            };
            match stmt {
                ast::Stmt::LetStmt(let_stmt) => {
                    self.merge_stmt_expansion(
                        &mut result,
                        StmtExpansion::Unit,
                        self.stmt_scratch.len(),
                    );
                    check_attrs(let_stmt.attrs(), &mut self.diagnostics);
                    // The initializer is lowered before the pattern, whose
                    // bindings it cannot see: `let x = x + 1;`, and so is
                    // the `else` block.
                    let init = let_stmt.initializer().map(|e| self.lower_expr(e));
                    if let (Some(init), Some(_)) = (let_stmt.initializer(), let_stmt.let_else()) {
                        self.check_let_else_init(init);
                    }
                    let else_branch = let_stmt
                        .let_else()
                        .map(|e| self.lower_opt_block(e.block_expr(), e.syntax()));
                    if let Some(pat @ ast::Pat::OrPat(_)) = let_stmt.pat() {
                        self.error(
                            pat.syntax().text_range(),
                            "`let` bindings require top-level or-patterns in parentheses",
                        );
                    }
                    let ty = let_stmt.ty().map(|ty| {
                        let range = ty.syntax().text_range();
                        let mut ty = self.lower_body_type(Some(ty));
                        let site = ImplTraitSite::NotAllowed("the type of variable bindings");
                        reject_impl_trait(&mut ty, site, &mut self.diagnostics);
                        let id = self.alloc_type(ty);
                        self.source_map.types.insert(id, range);
                        id
                    });
                    let pat = self.lower_top_pat(let_stmt.pat(), let_stmt.syntax(), PatSite::Let);
                    self.stmt_scratch.push(Stmt::Let {
                        pat,
                        ty,
                        init,
                        else_branch,
                    });
                }
                ast::Stmt::ExprStmt(expr_stmt) => {
                    check_attrs(expr_stmt.attrs(), &mut self.diagnostics);
                    let semicolon = expr_stmt.semicolon_token().is_some();
                    let at = self.stmt_scratch.len();
                    if let Some(ast::Expr::MacroExpr(m)) = expr_stmt.expr() {
                        let expansion = self.lower_macro_stmts(m, semicolon, false);
                        self.merge_stmt_expansion(&mut result, expansion, at);
                        continue;
                    }
                    let expr = self.lower_opt(expr_stmt.expr(), expr_stmt.syntax());
                    if semicolon {
                        self.merge_stmt_expansion(&mut result, StmtExpansion::Unit, at);
                        self.stmt_scratch.push(Stmt::Expr {
                            expr,
                            has_semicolon: true,
                        });
                    } else {
                        self.merge_stmt_expansion(&mut result, StmtExpansion::Expr(expr), at);
                    }
                }
                // Collected with the item tree, lowered on their own;
                // retained expansions also have their block items collected.
                ast::Stmt::Item(item) => {
                    self.merge_stmt_expansion(
                        &mut result,
                        StmtExpansion::Unit,
                        self.stmt_scratch.len(),
                    );
                    if self.expansion_depth > 0 && self.macro_tail_is_expr {
                        self.error(item.syntax().text_range(), "expected an expression");
                    } else if self.expansion_depth > 0
                        && !self
                            .expansion_file
                            .is_some_and(|file| self.syntax_file(item.syntax()) == Some(file))
                    {
                        self.unsupported(
                            item.syntax().text_range(),
                            "items made by macros in function bodies",
                        );
                    }
                }
            }
        }
        if let Some(tail) = tail {
            let at = self.stmt_scratch.len();
            let expansion = match tail {
                ast::Expr::MacroExpr(m) => {
                    self.check_attrs(m.syntax());
                    self.lower_macro_stmts(m, false, tail_requires_expression)
                }
                expr => StmtExpansion::Expr(self.lower_expr(expr)),
            };
            self.merge_stmt_expansion(&mut result, expansion, at);
        }
        result
    }

    /// A nonempty expansion displaces the previous possible tail. Insert it
    /// before the new expansion's statements to preserve evaluation order.
    fn merge_stmt_expansion(
        &mut self,
        previous: &mut StmtExpansion,
        next: StmtExpansion,
        at: usize,
    ) {
        if matches!(next, StmtExpansion::Empty) {
            return;
        }
        if let StmtExpansion::Expr(expr) = std::mem::replace(previous, next) {
            self.stmt_scratch.insert(
                at,
                Stmt::Expr {
                    expr,
                    has_semicolon: false,
                },
            );
        }
    }

    fn lower_if(&mut self, if_expr: ast::IfExpr<'_>) -> Expr {
        let syntax = if_expr.syntax();
        let scope = self.scopes.len();
        let condition = self.lower_condition(if_expr.condition(), syntax);
        let then_branch = self.lower_opt_block(if_expr.then_branch(), syntax);
        self.scopes.truncate(scope);
        let else_branch = if_expr.else_branch().map(|branch| match branch {
            ast::ElseBranch::Block(block) => self.lower_block(block),
            ast::ElseBranch::If(nested) => {
                let range = nested.syntax().text_range();
                let hir = self.lower_if(nested);
                self.alloc_expr(hir, range)
            }
        });
        Expr::If {
            condition,
            then_branch,
            else_branch,
        }
    }

    /// `while c { body }` is `loop { if c { body } else { break } }`; every
    /// node it adds maps to the `while`.
    fn lower_while(&mut self, while_expr: ast::WhileExpr<'_>) -> ExprId {
        let syntax = while_expr.syntax();
        let range = syntax.text_range();
        let label = self.loop_label(while_expr.label());
        let id = self.alloc_expr(Expr::Missing, range);
        self.loops.push((label, id, false));
        let scope = self.scopes.len();
        let condition = self.lower_condition(while_expr.condition(), syntax);
        let then_branch = self.lower_opt_block(while_expr.loop_body(), syntax);
        self.scopes.truncate(scope);
        self.loops.pop();
        let exit = self.alloc_expr(
            Expr::Break {
                value: None,
                target: Some(id),
            },
            range,
        );
        let else_branch = alloc_expr!(
            self,
            Expr::Block {
                stmts: self.lists.alloc([]),
                tail: Some(exit),
                is_unsafe: false,
            },
            range,
        );
        let body = self.alloc_expr(
            Expr::If {
                condition,
                then_branch,
                else_branch: Some(else_branch),
            },
            range,
        );
        self.exprs[id] = Expr::Loop {
            body,
            source: LoopSource::While,
        };
        id
    }

    /// What rustc forbids before the `else` of a `let`-`else`: an
    /// initializer ending in `}`, which reads as an `if`'s, and one that is
    /// `a && b` or `a || b`, which reads as a `let` chain.
    fn check_let_else_init(&mut self, init: ast::Expr<'_>) {
        let last = init
            .syntax()
            .tokens()
            .filter(|t| !t.kind().is_trivia())
            .last();
        if let Some(last) = last
            && last.kind() == flux_syntax::T!['}']
        {
            self.error(
                last.text_range(),
                "right curly brace `}` before `else` in a `let...else` statement not allowed",
            );
        } else if let ast::Expr::BinExpr(bin) = init
            && let Some(BinaryOp::Logic(op)) = bin.op_kind()
        {
            let op = if op == LogicOp::And { "&&" } else { "||" };
            self.error(
                init.syntax().text_range(),
                format!("a `{op}` expression cannot be directly assigned in `let...else`"),
            );
        }
    }

    /// The condition of an `if` or `while`: an expression, a `let`, or a
    /// chain of them joined by `&&`. The bindings of its `let`s stay in
    /// scope for the caller to end.
    fn lower_condition(&mut self, cond: Option<ast::Expr<'_>>, parent: SyntaxNode<'_>) -> ExprId {
        match cond {
            Some(ast::Expr::LetExpr(let_expr)) => {
                let range = let_expr.syntax().text_range();
                self.check_attrs(let_expr.syntax());
                let expr = self.lower_opt(let_expr.expr(), let_expr.syntax());
                let pat = self.lower_top_pat(let_expr.pat(), let_expr.syntax(), PatSite::Let);
                self.alloc_expr(Expr::Let { pat, expr }, range)
            }
            Some(ast::Expr::BinExpr(bin))
                if bin.op_kind() == Some(BinaryOp::Logic(LogicOp::And))
                    && Self::has_let(bin.syntax()) =>
            {
                let range = bin.syntax().text_range();
                if self.syntax_edition(bin.syntax()) != flux_syntax::Edition::E2024 {
                    self.error(range, "let chains are only allowed in Rust 2024 or later");
                }
                self.check_attrs(bin.syntax());
                let lhs = self.lower_condition(bin.lhs(), bin.syntax());
                let rhs = self.lower_condition(bin.rhs(), bin.syntax());
                let id = self.alloc_expr(
                    Expr::Binary {
                        op: BinaryOp::Logic(LogicOp::And),
                        lhs,
                        rhs,
                    },
                    range,
                );
                if let Some(token) = bin.op() {
                    self.source_map.ops.insert(id, token.text_range());
                }
                id
            }
            Some(ast::Expr::BinExpr(bin))
                if bin.op_kind() == Some(BinaryOp::Logic(LogicOp::Or))
                    && Self::has_let(bin.syntax()) =>
            {
                let range = bin
                    .op()
                    .map_or(bin.syntax().text_range(), |t| t.text_range());
                self.error(
                    range,
                    "`||` operators are not supported in let chain conditions",
                );
                self.alloc_expr(Expr::Missing, bin.syntax().text_range())
            }
            Some(expr) => self.lower_expr(expr),
            None => self.alloc_expr(Expr::Missing, parent.text_range()),
        }
    }

    /// Whether a chain of `&&` or `||` has a `let` in it.
    fn has_let(node: SyntaxNode<'_>) -> bool {
        match ast::Expr::cast(node) {
            Some(ast::Expr::LetExpr(_)) => true,
            Some(ast::Expr::BinExpr(bin)) if matches!(bin.op_kind(), Some(BinaryOp::Logic(_))) => {
                bin.lhs().is_some_and(|e| Self::has_let(e.syntax()))
                    || bin.rhs().is_some_and(|e| Self::has_let(e.syntax()))
            }
            _ => false,
        }
    }

    /// `match scrutinee { pat if guard => body, .. }`
    fn lower_match(&mut self, m: ast::MatchExpr<'_>) -> Expr {
        let scrutinee = self.lower_opt(m.expr(), m.syntax());
        let arms_start = self.arm_scratch.len();
        if let Some(list) = m.match_arm_list() {
            check_attrs(list.attrs(), &mut self.diagnostics);
            for arm in list.arms() {
                if !crate::item_tree::item_enabled(arm.syntax(), &mut self.diagnostics) {
                    continue;
                }
                check_attrs(arm.attrs(), &mut self.diagnostics);
                let scope = self.scopes.len();
                let pat = self.lower_top_pat(arm.pat(), arm.syntax(), PatSite::Match);
                let guard = arm
                    .match_guard()
                    .map(|g| self.lower_condition(g.condition(), g.syntax()));
                let body = self.lower_opt(arm.expr(), arm.syntax());
                self.scopes.truncate(scope);
                self.arm_scratch.push(MatchArm { pat, guard, body });
            }
        }
        Expr::Match {
            scrutinee,
            arms: self.lists.alloc(self.arm_scratch.drain(arms_start..)),
        }
    }

    /// A loop's label, `'a` in `'a: loop {}`.
    fn loop_label(&mut self, label: Option<ast::Label<'_>>) -> Option<Ident> {
        Some(self.label_name(label?.lifetime()?))
    }

    fn label_name(&mut self, lifetime: ast::Lifetime<'_>) -> Ident {
        let text = lifetime.text();
        if text == "'_"
            || text.strip_prefix('\'').is_some_and(|name| {
                SyntaxKind::from_keyword(name).is_some()
                    && (name != "gen"
                        || self.items.edition(self.module) == flux_syntax::Edition::E2024)
            })
        {
            self.error(
                lifetime.syntax().text_range(),
                "labels cannot use keyword names",
            );
        }
        Ident::new(
            crate::item_tree::lifetime_name(text),
            lifetime.syntax().ctxt(),
        )
    }

    /// The target of `break` or `continue` (`keyword`) at `range`: the
    /// innermost loop, or the loop/block with `label`. An unlabeled exit
    /// cannot cross a labeled block.
    fn loop_target(
        &mut self,
        range: TextRange,
        keyword: &str,
        label: Option<ast::Lifetime<'_>>,
    ) -> Option<ExprId> {
        if let Some(label) = label {
            let name = self.label_name(label);
            let found = self.find_label(name);
            if found.is_none() {
                self.error(
                    label.syntax().text_range(),
                    format!("use of undeclared label `{name}`"),
                );
            }
            if let Some((_, true)) = found
                && keyword == "continue"
            {
                self.error(range, "`continue` pointing to a labeled block");
                return None;
            }
            return found.map(|(id, _)| id);
        }
        if self.loops.last().is_some_and(|&(_, _, block)| block) {
            self.error(
                range,
                format!("unlabeled `{keyword}` inside of a labeled block"),
            );
            return None;
        }
        let target = self.loops.last().map(|&(_, id, _)| id);
        if target.is_none() {
            let place = if self.in_closure {
                "inside of a closure"
            } else {
                "outside of a loop"
            };
            self.error(range, format!("`{keyword}` {place}"));
        }
        target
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
    fn lower_for(&mut self, for_expr: ast::ForExpr<'_>) -> ExprId {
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

    /// `|a, b: T| body` or `move |x| -> R { .. }`, whose body sees the
    /// bindings in scope here but not the loops.
    fn lower_closure(&mut self, closure: ast::ClosureExpr<'_>) -> ExprId {
        let syntax = closure.syntax();
        let range = syntax.text_range();
        let is_async = closure.async_token().is_some();
        let is_move = closure.move_token().is_some();
        let scope = self.scopes.len();
        let loops = std::mem::take(&mut self.loops);
        let in_closure = std::mem::replace(&mut self.in_closure, true);
        let in_async = std::mem::replace(&mut self.in_async, is_async);
        let params_start = self.pat_scratch.len();
        let types_start = self.param_type_scratch.len();
        for param in closure.param_list().into_iter().flat_map(|l| l.params()) {
            if !crate::item_tree::item_enabled(param.syntax(), &mut self.diagnostics) {
                continue;
            }
            check_attrs(param.attrs(), &mut self.diagnostics);
            let checkpoint = self.scopes.len();
            let pat = self.lower_top_pat(param.pat(), param.syntax(), PatSite::Param);
            let duplicates: Vec<_> = self.scopes.names_shadowing(scope, checkpoint).collect();
            for name in duplicates {
                let at = self.source_map.pats.get(pat).copied().unwrap_or(range);
                self.error(
                    at,
                    format!("identifier `{name}` is bound more than once in this parameter list"),
                );
            }
            let ty = param.ty().map(|ty| {
                let at = ty.syntax().text_range();
                let mut ty = self.lower_body_type(Some(ty));
                let site = ImplTraitSite::NotAllowed("closure parameters");
                reject_impl_trait(&mut ty, site, &mut self.diagnostics);
                let id = self.alloc_type(ty);
                self.source_map.types.insert(id, at);
                id
            });
            self.pat_scratch.push(pat);
            self.param_type_scratch.push(ty);
        }
        let ret = closure.ret_type().map(|ret| {
            let at = ret
                .ty()
                .map_or(ret.syntax().text_range(), |t| t.syntax().text_range());
            let mut ty = self.lower_body_type(ret.ty());
            let site = ImplTraitSite::NotAllowed("closure return types");
            reject_impl_trait(&mut ty, site, &mut self.diagnostics);
            let id = self.alloc_type(ty);
            self.source_map.types.insert(id, at);
            id
        });
        let body = self.lower_opt(closure.body(), syntax);
        self.scopes.truncate(scope);
        self.loops = loops;
        self.in_closure = in_closure;
        self.in_async = in_async;
        let (params, body, ret) = if is_async {
            let mut params: Vec<_> = self.pat_scratch.drain(params_start..).collect();
            let statements = self.async_parameter_bindings(&mut params, range);
            let body = self.async_future(statements, body, ret, Some(is_move), range);
            (self.lists.alloc(params), body, None)
        } else {
            (self.lists.alloc(self.pat_scratch.drain(params_start..)), body, ret)
        };
        alloc_expr!(
            self,
            Expr::Closure {
                params,
                param_types: self
                    .lists
                    .alloc(self.param_type_scratch.drain(types_start..)),
                ret,
                body,
                is_move,
                is_async: false,
            },
            range,
        )
    }

    /// A path expression, called if `call` is the call's range.
    fn lower_path_expr(&mut self, path: ast::PathExpr<'_>, call: Option<TextRange>) -> ExprId {
        self.lower_value_path(path.path(), path.syntax().text_range(), call)
    }

    /// A path in the value namespace, at `range`, as a `Path` expression.
    fn lower_value_path(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        call: Option<TextRange>,
    ) -> ExprId {
        let segment = path
            .filter(|p| p.qualifier().is_some())
            .and_then(|p| p.segment()?.name_ref())
            .map(|n| n.syntax().text_range());
        let (res, generics) = self.resolve_path(path, range, call);
        let id = self.alloc_expr(Expr::Path(res), range);
        if let Some(generics) = generics {
            self.generic_args.insert(id, generics);
        }
        if let Some(segment) = segment {
            self.source_map.segments.insert(id, segment);
        }
        id
    }

    /// A path expression's meaning and generic arguments.
    fn resolve_path(
        &mut self,
        path: Option<ast::Path<'_>>,
        range: TextRange,
        call: Option<TextRange>,
    ) -> (Res, Option<PathGenerics>) {
        self.path_ctxt = path.map_or(0, |p| p.syntax().ctxt());
        let Some(path) = path.and_then(|p| self.lower_body_path(p)) else {
            return (Res::Err, None);
        };
        path.reject_bindings(&mut self.diagnostics);
        if let Some(candidate) = self.qualified_variant_path(&path) {
            if let Some(args) = path
                .args(0)
                .filter(|args| !args.types.is_empty() || !args.lifetimes.is_empty())
            {
                self.error(args.range, "type arguments are not allowed on this type");
            }
            let res = self.resolve_value(&candidate, range, call);
            let qself = path.qself.as_ref().expect("qualified constructor");
            let written = self.alloc_type(qself.ty.clone());
            self.source_map.types.insert(written, qself.ty_range);
            return (
                res,
                Some(PathGenerics {
                    qualified_constructor: Some(written),
                    ..PathGenerics::default()
                }),
            );
        }
        let res = self.resolve_value(&path, range, call);
        let last = path.segments.len() - 1;
        let (item, ty) = match res {
            Res::Assoc { .. } if path.qself.is_none() && last > 0 => (Some(last), Some(last - 1)),
            Res::Assoc { .. } => (Some(last), None),
            Res::Function(f) if self.items.functions[f].owner.is_some() && last > 0 => {
                (Some(last), Some(last - 1))
            }
            Res::Function(_) | Res::Struct(_) => (Some(last), None),
            Res::Variant(..) if last > 0 => (Some(last), Some(last - 1)),
            Res::Variant(..) => (Some(last), None),
            Res::Const(c) if self.items.consts[c].owner.is_some() && last > 0 => {
                (None, Some(last - 1))
            }
            Res::Local(_) | Res::Const(_) | Res::Static(_) | Res::ConstParam(_) => (None, None),
            Res::Err => return (res, None),
        };
        // `Self` has no generic arguments of its own.
        let is_self = |i: usize| {
            path.anchor == PathAnchor::Plain && i == 0 && path.segments[0] == kw::SelfUpper
        };
        let self_type = match res {
            Res::Struct(_) => item.is_some_and(is_self),
            _ => ty.is_some_and(is_self),
        };
        let ty = ty.filter(|&i| !is_self(i));
        let item = item.filter(|&i| !is_self(i));
        // A variant through a type alias, `A::V`: the alias's arguments.
        if let Res::Variant(..) = res
            && last > 0
            && let Some(alias) = self.alias_prefix(&path, last, range)
        {
            let mut generics = self
                .path_generics(&path, range, item, ty, res)
                .unwrap_or_default();
            generics.ty = None;
            generics.alias = Some(alias);
            return (res, Some(generics));
        }
        // A constant has no generic parameters.
        let last_args = path.args(last).filter(|_| matches!(res, Res::Const(_)));
        if let Some(args) = last_args {
            let got = args.types.len();
            let (s, verb) = if got == 1 { ("", "was") } else { ("s", "were") };
            let what = match res {
                Res::Const(c) if self.items.consts[c].owner.is_some() => "associated constant",
                _ => "constant",
            };
            self.error(
                path.range(last, range),
                format!(
                    "{what} takes 0 generic arguments but {got} generic argument{s} {verb} supplied"
                ),
            );
        }
        let mut generics = self.path_generics(&path, range, item, ty, res);
        if self_type {
            generics.get_or_insert_default().self_type = true;
        }
        if path.qself.is_some() && path.segments.len() == 1 && matches!(res, Res::Assoc { .. }) {
            generics.get_or_insert_default().qualified = true;
        }
        // `<T as Tr<A>>::f`: the trait's arguments.
        if let Res::Assoc {
            trait_: Some(_), ..
        } = res
            && let Some(trait_path) = path.qself.as_ref().and_then(|q| q.trait_.as_ref())
        {
            let last = trait_path.segments.len().saturating_sub(1);
            for (i, args) in trait_path.args.iter().enumerate() {
                let Some(args) = args else {
                    continue;
                };
                if i == last {
                    let segment = trait_path.range(i, range);
                    generics.get_or_insert_default().ty = Some(self.segment_args(segment, args));
                } else {
                    let name = trait_path.segments[i];
                    let at = args.ranges.first().copied().unwrap_or(args.range);
                    self.error(
                        at,
                        format!("type arguments are not allowed on module `{name}`"),
                    );
                }
            }
        }
        (res, generics)
    }

    /// A value constructor `<E<Args>>::Variant` names the same variant and
    /// owner arguments as an ordinary path. Keep trait-qualified and other
    /// type-relative paths for associated-item resolution.
    fn qualified_variant_path(&self, path: &Path) -> Option<Path> {
        let qself = path.qself.as_ref()?;
        let TypeRef::Path(prefix) = &qself.ty else {
            return None;
        };
        if qself.trait_.is_some() || prefix.qself.is_some() || path.segments.len() != 1 {
            return None;
        }
        let last = prefix.segments.len();
        let candidate = Path {
            segments: prefix
                .segments
                .iter()
                .chain(&path.segments)
                .copied()
                .collect(),
            ranges: (0..last)
                .map(|i| prefix.range(i, qself.ty_range))
                .chain(path.ranges.iter().copied())
                .collect(),
            args: Box::default(),
            ..prefix.clone()
        };
        matches!(
            self.items.resolve(self.module, &candidate, Ns::Values),
            Ok(Resolved::Def(Def::Variant(..)))
                | Err(ResolveError::Private {
                    resolved: Resolved::Def(Def::Variant(..)),
                    ..
                })
        )
        .then_some(candidate)
    }

    /// The generic arguments of `path`, which resolved to `res`, after its
    /// `item` and `ty` segments, reporting any after other segments.
    fn path_generics(
        &mut self,
        path: &Path,
        range: TextRange,
        item: Option<usize>,
        ty: Option<usize>,
        res: Res,
    ) -> Option<PathGenerics> {
        if path.args.is_empty() {
            return None;
        }
        let mut generics = PathGenerics::default();
        for (i, args) in path.args.iter().enumerate() {
            let Some(args) = args else {
                continue;
            };
            let segment = path.range(i, range);
            if Some(i) == item {
                generics.item = Some(self.segment_args(segment, args));
            } else if Some(i) == ty {
                generics.ty = Some(self.segment_args(segment, args));
            } else {
                let name = path.segments[i];
                let last = i + 1 == path.segments.len();
                let what = match res {
                    // Reported with the constant's arguments.
                    Res::Const(_) if last => continue,
                    Res::Struct(_) if last && name == kw::SelfUpper => {
                        "self constructor".to_owned()
                    }
                    _ if name == kw::SelfUpper => "self type".to_owned(),
                    Res::Local(_) => "local variable".to_owned(),
                    _ if crate::is_primitive(name) && i + 2 == path.segments.len() => {
                        format!("builtin type `{name}`")
                    }
                    _ => format!("module `{name}`"),
                };
                let at = args.ranges.first().copied().unwrap_or(args.range);
                self.error(at, format!("type arguments are not allowed on {what}"));
            }
        }
        (generics.item.is_some() || generics.ty.is_some()).then_some(generics)
    }

    /// Generic arguments in an expression, as types of the body.
    fn segment_args(&mut self, segment: TextRange, args: &GenericArgs) -> SegmentArgs {
        let types = args
            .types
            .iter()
            .zip(&args.ranges)
            .map(|(ty, &range)| {
                let id = self.alloc_type(ty.clone());
                self.source_map.types.insert(id, range);
                id
            })
            .collect();
        SegmentArgs {
            segment,
            range: args.range,
            lifetimes: args.lifetimes.clone(),
            types,
        }
    }

    /// A path in the value namespace: a local, a function, an associated
    /// function, or a tuple or unit struct. `call` is the call's range if
    /// it is called, which changes rustc's messages.
    fn resolve_value(&mut self, path: &Path, range: TextRange, call: Option<TextRange>) -> Res {
        if let Some(name) = path.as_name() {
            if let Some(binding) = self.lookup_local(name, self.path_ctxt) {
                return Res::Local(binding);
            }
            if self.const_params.contains(&name) {
                return Res::ConstParam(name);
            }
            if name == kw::SelfLower {
                self.error(range, "cannot find value `self` in this scope");
                return Res::Err;
            }
            if name == kw::SelfUpper {
                let Some(strukt) = self.self_type(range) else {
                    return Res::Err;
                };
                if self.items.structs[strukt].is_enum() {
                    self.error(
                        range,
                        "the `Self` constructor can only be used with tuple or unit structs",
                    );
                    return Res::Err;
                }
                if self.items.structs[strukt].kind == StructKind::Record {
                    self.error(
                        range,
                        "the `Self` constructor can only be used with tuple or unit structs",
                    );
                    return Res::Err;
                }
                return Res::Struct(strukt);
            }
        }
        if path.qself.is_some() {
            return self.resolve_qualified(path, range);
        }
        // A trait implementation's concrete enum variants still resolve in
        // the item namespace, including its privacy and availability checks.
        let concrete_self_variant = path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && path.segments[0] == kw::SelfUpper
            && self.self_target.is_some_and(|target| {
                matches!(target, ImplTarget::Struct(strukt)
                    if self.items.structs[strukt].variant_named(path.segments[1]).is_some())
            });
        // `T::f`, and `Self::f` in a trait or a trait's block: an item of
        // a trait, or of `Self`'s type, that type checking finds.
        if path.anchor == PathAnchor::Plain
            && path.segments.len() > 1
            && (self.generics.contains(&path.segments[0])
                || (path.segments[0] == kw::SelfUpper
                    && self.self_is_any
                    && !concrete_self_variant))
        {
            if path.segments.len() > 3 {
                self.unsupported(path.range(1, range), "associated types of associated types");
                return Res::Err;
            }
            return self.type_relative(path, path.segments.len() - 1, range);
        }
        // `Self::f`: an associated function of this block's type.
        let resolved = match (path.anchor, path.segments.first()) {
            (PathAnchor::Plain, Some(&first))
                if first == kw::SelfUpper && path.segments.len() > 1 =>
            {
                match self.self_target {
                    Some(target) => {
                        self.items
                            .resolve_assoc(self.module, target, path, 1, Ns::Values)
                    }
                    None => {
                        if !self.in_impl {
                            self.error(path.range(0, range), "cannot find `Self` in this scope");
                        }
                        return Res::Err;
                    }
                }
            }
            _ => self.items.resolve(self.module, path, Ns::Values),
        };
        // Modules may coexist with primitive types. A bare primitive prefix
        // can still name its associated items when module lookup finds none;
        // qualified paths and renamed module bindings remain module-only.
        let resolved = if path.anchor == PathAnchor::Plain
            && path.segments.len() == 2
            && crate::is_primitive(path.segments[0])
            && matches!(
                resolved,
                Err(ResolveError::NotFound { .. } | ResolveError::Failed { .. })
            )
            && matches!(
                self.items.lookup(self.module, path.segments[0], Ns::Types),
                Some(Resolved::Def(Def::Module(_)))
            ) {
            self.items.resolve_assoc(
                self.module,
                ImplTarget::Primitive(path.segments[0]),
                path,
                1,
                Ns::Values,
            )
        } else {
            resolved
        };
        match self.reported(resolved, path, range) {
            Ok(Resolved::TypeRelative(index)) => self.type_relative(path, index, range),
            Ok(Resolved::TraitItem(t, _)) => Res::Assoc {
                ty: None,
                trait_: Some(t),
                name: path.segments[path.segments.len() - 1],
            },
            Ok(Resolved::Def(Def::Function(f)) | Resolved::Assoc(f)) => Res::Function(f),
            Ok(Resolved::Def(Def::Const(c)) | Resolved::AssocConst(c)) => Res::Const(c),
            Ok(Resolved::Def(Def::Static(c))) => Res::Static(c),
            Ok(Resolved::Def(Def::Variant(e, v))) => Res::Variant(e, v),
            Ok(Resolved::Def(Def::Struct(strukt))) if self.items.structs[strukt].is_enum() => {
                self.error(
                    range,
                    format!(
                        "expected value, found enum `{}`",
                        path.segments[path.segments.len() - 1]
                    ),
                );
                Res::Err
            }
            Ok(Resolved::Def(Def::Struct(strukt))) => {
                let s = &self.items.structs[strukt];
                let private = s.kind == StructKind::Tuple
                    && s.fields
                        .iter()
                        .any(|f| !self.items.is_visible(f.vis, self.module));
                if private {
                    let last = path.segments.len() - 1;
                    let message = format!("tuple struct constructor `{}` is private", s.name);
                    self.error(path.range(last, range), message);
                }
                Res::Struct(strukt)
            }
            Ok(Resolved::SelfType) => self.resolve_value(&Path::single(kw::SelfUpper), range, call),
            Ok(_) => {
                self.unsupported(range, "paths like this");
                Res::Err
            }
            Err(e @ ResolveError::Failed { .. }) => {
                let ResolveError::Failed { message, .. } = &e else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                Res::Err
            }
            Err(ResolveError::Private { .. } | ResolveError::Reported) => Res::Err,
            Err(ResolveError::NotFound {
                module: None,
                segment: 0,
            }) if path.as_name().is_some_and(|name| self.outer_local(name)) => {
                let message = if self.place.is_some_and(|p| p.function.is_none()) {
                    "attempt to use a non-constant value in a constant"
                } else {
                    "can't capture dynamic environment in a fn item"
                };
                self.error(range, message);
                Res::Err
            }
            Err(ResolveError::NotFound { segment, module }) => {
                // A struct with named fields is only in the type namespace,
                // so is a variant with them.
                let in_types = self.items.resolve(self.module, path, Ns::Types);
                if let Ok(Resolved::Def(Def::Variant(..))) = in_types {
                    self.error(
                        range,
                        format!("expected value, found struct variant `{path}`"),
                    );
                    return Res::Err;
                }
                let is_struct = matches!(in_types, Ok(Resolved::Def(Def::Struct(_))));
                let is_alias = matches!(in_types, Ok(Resolved::Def(Def::TypeAlias(_))));
                let name = path.segments[segment];
                let place = match module {
                    // rustc's wording for `self::f`.
                    Some(_) if path.anchor == PathAnchor::SelfModule && segment == 0 => {
                        "module `self`".to_owned()
                    }
                    Some(module) => self.items.in_module(module),
                    None => "this scope".to_owned(),
                };
                let (message, range) = match call {
                    // rustc reports the whole call for a struct called like
                    // a function.
                    Some(call) if is_struct => (
                        format!(
                            "cannot find function, tuple struct or tuple variant `{name}` in {place}"
                        ),
                        call,
                    ),
                    Some(_) if is_alias => (
                        format!(
                            "cannot find function, tuple struct or tuple variant `{name}` in {place}"
                        ),
                        path.range(segment, range),
                    ),
                    Some(_) => (
                        format!("cannot find function `{name}` in {place}"),
                        path.range(segment, range),
                    ),
                    None => (
                        format!("cannot find value `{name}` in {place}"),
                        path.range(segment, range),
                    ),
                };
                self.error(range, message);
                Res::Err
            }
        }
    }

    /// Whether `name` is a local of a function this item is declared in
    /// (a parameter, or a binding before the item), which it cannot use.
    fn outer_local(&self, name: Symbol) -> bool {
        let Some(place) = self.place else {
            return false;
        };
        let mut module = Some(self.module);
        let mut seen: Vec<FunctionId> = Vec::new();
        let mut anon_in = self.anon_in;
        while let Some(m) = module {
            let outer = match anon_in.take() {
                Some(f) => f,
                None => {
                    let data = &self.items.modules[m];
                    module = data.parent;
                    let Some(outer) = data.block.and_then(|b| b.function) else {
                        continue;
                    };
                    outer
                }
            };
            if Some(outer) == place.function || seen.contains(&outer) {
                continue;
            }
            seen.push(outer);
            let function = &self.items.functions[outer];
            if function.loc.file != place.file {
                continue;
            }
            let mut names = Vec::new();
            visible_bindings(place.tree.node(function.node), place.item_start, &mut names);
            let is_self = name == kw::SelfLower && function.has_self;
            if is_self || names.iter().any(|n| *n == name.as_str()) {
                return true;
            }
        }
        false
    }

    /// `T::f`, where the segments before `index` name a type `T`, and
    /// segment `index` is the last.
    fn type_relative(&mut self, path: &Path, index: usize, range: TextRange) -> Res {
        let prefix = Path {
            segments: path.segments[..index].into(),
            ranges: path.ranges[..index.min(path.ranges.len())].into(),
            args: path.args[..index.min(path.args.len())].into(),
            ..path.clone()
        };
        let ty_range = TextRange::new(
            range.start(),
            path.range(index - 1, range).end().max(range.start()),
        );
        let ty = self.alloc_type(TypeRef::Path(prefix));
        self.source_map.types.insert(ty, ty_range);
        Res::Assoc {
            ty: Some(ty),
            trait_: None,
            name: path.segments[index],
        }
    }

    /// `<T as Tr>::f` or `<T>::f`.
    fn resolve_qualified(&mut self, path: &Path, range: TextRange) -> Res {
        let qself = path.qself.as_ref().expect("a qualified path");
        if path.segments.len() == 2 {
            return self.type_relative(path, 1, range);
        }
        if path.segments.len() != 1 {
            self.unsupported(path.range(0, range), "associated types of associated types");
            return Res::Err;
        }
        let name = path.segments[0];
        let trait_ = match &qself.trait_ {
            None => None,
            Some(trait_path) => {
                let bound = Bound {
                    bound_lifetimes: Box::default(),
                    path: trait_path.clone(),
                    range: qself.range,
                };
                let (t, e) = self.items.resolve_trait(self.module, &bound);
                if let Some((at, message)) = e {
                    self.error(at, message);
                }
                let Some(t) = t else {
                    return Res::Err;
                };
                let data = &self.items.traits[t];
                if data.value(self.items, name).is_none() {
                    let message = format!(
                        "cannot find method or associated constant `{name}` in trait `{}`",
                        data.name
                    );
                    self.error(path.range(0, range), message);
                    return Res::Err;
                }
                Some(t)
            }
        };
        let ty = self.alloc_type(qself.ty.clone());
        self.source_map.types.insert(ty, qself.ty_range);
        Res::Assoc {
            ty: Some(ty),
            trait_,
            name,
        }
    }

    /// A tuple struct's constructor is private wherever any of its fields
    /// is.
    fn check_constructor_privacy(
        &mut self,
        strukt: StructId,
        path: Option<ast::Path<'_>>,
        range: TextRange,
    ) {
        let s = &self.items.structs[strukt];
        if s.kind == StructKind::Tuple
            && s.fields
                .iter()
                .any(|f| !self.items.is_visible(f.vis, self.module))
        {
            let message = format!("tuple struct constructor `{}` is private", s.name);
            let range = path
                .and_then(|p| p.segment())
                .and_then(|s| s.name_ref())
                .map_or(range, |n| n.syntax().text_range());
            self.error(range, message);
        }
    }

    /// Reports a private item in `path` and carries on with it, as rustc
    /// does.
    fn reported(
        &mut self,
        result: Result<Resolved, ResolveError>,
        path: &Path,
        range: TextRange,
    ) -> Result<Resolved, ResolveError> {
        match result {
            Err(e @ ResolveError::Private { .. }) => {
                let ResolveError::Private {
                    message, resolved, ..
                } = &e
                else {
                    unreachable!()
                };
                self.error(e.range(path, range), message.clone());
                Ok(*resolved)
            }
            result => result,
        }
    }

    /// The struct `Self` names here, as a value.
    fn self_type(&mut self, range: TextRange) -> Option<StructId> {
        if !self.in_impl {
            self.error(range, "cannot find value `Self` in this scope");
        }
        self.self_struct()
    }

    fn self_struct(&self) -> Option<StructId> {
        match self.self_target {
            Some(ImplTarget::Struct(strukt)) => Some(strukt),
            _ => None,
        }
    }

    /// A name in the value namespace.
    fn resolve_name(&mut self, name: Symbol, range: TextRange) -> Res {
        self.resolve_value(&Path::single(name), range, None)
    }

    fn lower_literal(&mut self, literal: ast::Literal<'_>) -> Expr {
        let range = literal.syntax().text_range();
        let Some(token) = literal.value() else {
            return Expr::Missing;
        };
        match literal.kind() {
            Some(LiteralKind::Int | LiteralKind::Float) => {
                match if literal.kind() == Some(LiteralKind::Float) {
                    parse_float(token.text())
                } else {
                    parse_int(token.text())
                } {
                    Ok(literal) => Expr::Literal(literal),
                    Err(message) => {
                        self.error(range, message);
                        Expr::Missing
                    }
                }
            }
            Some(LiteralKind::Bool(value)) => Expr::Literal(Literal::Bool(value)),
            Some(kind) => {
                let text = token.text();
                let value = match kind {
                    LiteralKind::Char => unescape_char(text).map(Literal::Char),
                    LiteralKind::Byte => unescape_byte(text).map(|b| Literal::Int {
                        value: b.into(),
                        suffix: Some(sym::u8),
                    }),
                    LiteralKind::String => unescape_str(text).map(|s| Literal::Str(s.into())),
                    LiteralKind::ByteString => {
                        unescape_byte_str(text).map(|b| Literal::ByteStr(b.into()))
                    }
                    _ => unescape_c_str(text).map(|b| Literal::CStr(b.into())),
                };
                match value {
                    Ok(literal) => Expr::Literal(literal),
                    Err(message) => {
                        self.error(range, message);
                        Expr::Missing
                    }
                }
            }
            None => Expr::Missing,
        }
    }

    /// A whole pattern: of a parameter, a `let`, a `match` arm or a
    /// `let` condition. Its bindings come into scope as they are made.
    fn lower_top_pat(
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

    fn lower_pat(
        &mut self,
        pat: Option<ast::Pat<'_>>,
        parent: SyntaxNode<'_>,
        site: PatSite,
    ) -> PatId {
        let edition = self.syntax_edition(pat.map_or(parent, |pat| pat.syntax()));
        let id = self.lower_pat_inner(pat, parent, site);
        self.source_map.pat_editions.insert(id, edition);
        id
    }

    fn lower_pat_inner(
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
                let Some(ExpandedBody { parse, .. }) = self.expand(m.syntax(), Fragment::Pat)
                else {
                    return self.alloc_pat(Pat::Missing, range);
                };
                let root = parse.tree().root();
                let inner = root.children().find_map(ast::Pat::cast);
                self.expansion_depth += 1;
                crate::item_tree::body_expansion(1);
                let id = self.lower_pat(inner, root, site);
                self.expansion_depth -= 1;
                crate::item_tree::body_expansion(-1);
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
    fn pat_generics(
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
    fn names_value(&self, path: Option<ast::Path<'_>>) -> bool {
        let Some(path) = path.and_then(|p| lower_generic_path(p, &mut Vec::new())) else {
            return false;
        };
        if path.qself.is_some() {
            return true;
        }
        let first = path.segments[0];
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
            if self.generics.contains(&first) || (first == kw::SelfUpper && self.self_is_any) {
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
    fn lower_const_pat(&mut self, path: Option<ast::Path<'_>>, range: TextRange) -> PatId {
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
    fn lower_literal_pat(&mut self, pat: ast::LiteralPat<'_>) -> Option<ExprId> {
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
    fn lower_range_pat(&mut self, pat: ast::RangePat<'_>) -> Pat {
        let range = pat.syntax().text_range();
        let Some(op) = pat.op() else {
            return Pat::Missing;
        };
        // `a...b` is `a..=b`, which edition 2021 made an error.
        if op.kind() == flux_syntax::T![...] {
            if pat.start().is_none() {
                self.error(range, "range-to patterns with `...` are not allowed");
                return Pat::Missing;
            }
            if !matches!(
                op.edition(),
                flux_syntax::Edition::E2015 | flux_syntax::Edition::E2018
            ) && pat.end().is_some()
            {
                self.error(range, "`...` range patterns are deprecated");
                return Pat::Missing;
            }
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
    fn lower_or_pat(&mut self, or: ast::OrPat<'_>, site: PatSite) -> Pat {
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
    fn lower_ident_pat(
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
        if !local && self.const_params.contains(&name) {
            if plain {
                self.error(
                    range,
                    "constant parameters cannot be referenced in patterns",
                );
            } else {
                let site = match site {
                    PatSite::Let => "let bindings",
                    PatSite::Param => "function parameters",
                    PatSite::Match => "match bindings",
                };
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
                let site = match site {
                    PatSite::Let => "let bindings",
                    PatSite::Param => "function parameters",
                    PatSite::Match => "match bindings",
                };
                self.error(range, format!("{site} cannot shadow constants"));
                None
            }
            Some(Resolved::Def(Def::Static(_))) => {
                let site = match site {
                    PatSite::Let => "let bindings",
                    PatSite::Param => "function parameters",
                    PatSite::Match => "match bindings",
                };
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
            let site = match site {
                PatSite::Let => "let bindings",
                PatSite::Param => "function parameters",
                PatSite::Match => "match bindings",
            };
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
                if self.pat_binds.iter().any(|&(n, _)| n == ident_name) {
                    self.error(
                        range,
                        format!("identifier `{name}` is bound more than once in the same pattern"),
                    );
                }
                let binding = self.bindings.alloc(Binding {
                    name,
                    mutable: ident.mut_token().is_some(),
                    by_ref,
                });
                self.scopes.push((ident_name, binding));
                binding
            }
        };
        if ident.ref_token().is_some() && ident.mut_token().is_some() {
            // `ref mut x`: the binding itself is not mutable.
            self.bindings[binding].mutable = false;
        }
        self.pat_binds.push((ident_name, binding));
        Pat::Bind { binding, sub }
    }

    /// `[a, .., z]`, `[x, rest @ ..]`: the patterns before and after the
    /// `..` (one at most), and what it is.
    fn lower_slice_pat(&mut self, slice: ast::SlicePat<'_>, site: PatSite) -> Pat {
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
                    Some(self.alloc_pat(bound, range))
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
    fn lower_tuple_fields(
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
    fn lower_record_pat(&mut self, record: ast::RecordPat<'_>, site: PatSite) -> PatId {
        let range = record.syntax().text_range();
        let target = self.resolve_pattern_variant(record.path(), true);
        let fields_start = self.pat_field_scratch.len();
        let ranges_start = self.pat_field_range_scratch.len();
        let mut rest = false;
        if let Some(list) = record.record_pat_field_list() {
            rest = list.rest_pat().is_some();
            // `..` must come last: rustc reports what follows it.
            if let Some(dots) = list.rest_pat() {
                let after = list
                    .syntax()
                    .tokens()
                    .filter(|t| !t.kind().is_trivia())
                    .find(|t| t.raw_range().start() >= dots.syntax().raw_range().end());
                if let Some(token) = after
                    && token.kind() != flux_syntax::T!['}']
                {
                    let message = format!("expected `}}`, found `{}`", token.text());
                    self.error(token.text_range(), message);
                }
            }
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
        if matches!(target, PatternVariant::Nominal(strukt, _) if self.items.structs[strukt].is_union) {
            self.pat_field_scratch.truncate(fields_start);
            self.pat_field_range_scratch.truncate(ranges_start);
            self.error(range, "union patterns are not supported yet");
            return self.alloc_pat(Pat::Missing, range);
        }
        let fields = self.lists.alloc(self.pat_field_scratch.drain(fields_start..));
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
