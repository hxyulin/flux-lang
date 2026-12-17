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
    MatchArm, Pat, PatId, PathGenerics, RecordTarget, Res, SegmentArgs, Stmt, VariantPatternFields,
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
// After the macros it uses.
mod derive;
mod desugar;
mod pat;
mod path;
use scopes::{Ident, Scopes};

/// Where a pattern binds, for "cannot shadow" messages.
#[derive(Clone, Copy)]
enum PatSite {
    Let,
    Param,
    Match,
}

impl PatSite {
    fn describe(self) -> &'static str {
        match self {
            PatSite::Let => "let bindings",
            PatSite::Param => "function parameters",
            PatSite::Match => "match bindings",
        }
    }
}

/// The innermost body around an expression.
#[derive(Clone, Copy, PartialEq)]
enum BodyKind {
    Function,
    Closure,
    /// A constant's value, which `return` cannot leave.
    Constant,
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
        ctx.body_kind = BodyKind::Constant;
        ctx.macro_scope = data.macro_scope;
        ctx.place = Some(Place {
            tree,
            retained: true,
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
    ctx.body_kind = BodyKind::Constant;
    ctx.macro_scope = data.macro_scope;
    ctx.place = Some(Place {
        tree,
        retained: true,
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
        return derive::derived_body(items, function, strukt, derive);
    }
    if let Some((strukt, variant)) = data.ctor {
        let _file = crate::item_tree::TypesFile::enter(data.loc.file);
        return ctor_body(items, function, strukt, variant);
    }
    let node = tree.node(data.node);
    let f = ast::Fn::cast(node).expect("functions point at FN nodes");
    lower_function(f, items, function, true)
}

/// Lowers a function parsed separately at its original source coordinates.
/// Its declaration and name-resolution scope must already be in `items`.
/// Its body must have no expansions or items collected by syntax node ID.
pub fn lower_function_body<'a>(
    f: ast::Fn<'a>,
    items: &'a ItemTree,
    function: FunctionId,
) -> LoweredBody {
    lower_function(f, items, function, false)
}

fn lower_function<'a>(
    f: ast::Fn<'a>,
    items: &'a ItemTree,
    function: FunctionId,
    retained: bool,
) -> LoweredBody {
    let data = &items.functions[function];
    let _file = crate::item_tree::TypesFile::enter(data.loc.file);
    let tree = f.syntax().tree();
    let mut ctx = Ctx::new(items, data.loc.module, data.owner, Some(&data.generics));
    ctx.macro_scope = data.macro_scope;
    ctx.place = Some(Place {
        tree,
        retained,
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
            let bound = ctx.scopes.len();
            params.push(ctx.lower_top_pat(param.pat(), param.syntax(), PatSite::Param));
            ctx.check_duplicate_params(0, bound);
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
                    ctx.source_map
                        .pats
                        .get(param)
                        .copied()
                        .unwrap_or(data.sig_range),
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
                f.body()
                    .map_or(data.item_range, |body| body.syntax().text_range()),
                "naked function bodies must contain a single `naked_asm!` invocation",
            );
        }
    }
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
    /// Whether this tree's node IDs are those collected by the item tree.
    retained: bool,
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
    included: Option<Arc<Literal>>,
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
    /// The loop whose `while` condition is being lowered.
    while_condition: Option<ExprId>,
    /// What `return` leaves, and a loop outside `break` cannot.
    body_kind: BodyKind,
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
    /// For each hygiene context an expansion made, the context its
    /// tokens had in the definition, and for a macro defined in this
    /// body, how many bindings and loops were in scope there: its
    /// tokens see those.
    ctxt_parents: FxHashMap<u32, (u32, Option<(usize, usize)>)>,
    /// The hygiene context of the path being resolved.
    path_ctxt: u32,
}

/// What lowering a macro expansion in a body changed, to restore after.
struct ExpansionScope {
    outer_file: Option<FileId>,
    /// Types in the expansion are lowered from its file, while it lives.
    _types: Option<crate::item_tree::TypesFile>,
    /// Active body expansion guard when no retained file was entered.
    _body_expansion: Option<crate::item_tree::BodyExpansionGuard>,
}

/// A macro defined in the body being lowered, with how many bindings
/// and loops were in scope at its definition.
pub(crate) struct LocalMacro {
    pub(crate) def: MacroDef,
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
            while_condition: None,
            body_kind: BodyKind::Function,
            in_async: false,
            anon_in: None,
            diagnostics: Vec::new(),
            macro_scope: None,
            local_macros: Vec::new(),
            expansion_depth: 0,
            elidable_expansion_root: None,
            expansion_file: None,
            ctxt_parents: FxHashMap::default(),
            path_ctxt: 0,
        }
    }

    fn finish(mut self, params: Vec<PatId>, root: ExprId) -> LoweredBody {
        let params = self.lists.alloc(params);
        let closures = (self.exprs.iter())
            .filter(|(_, expr)| matches!(expr, Expr::Closure { .. }))
            .map(|(id, _)| id)
            .collect();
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
                closures,
            },
            source_map: self.source_map,
            diagnostics: self.diagnostics,
        }
    }

    /// The number of locals outside the innermost block in this body that
    /// declares or imports `name`, which hides them and the generic
    /// parameters.
    fn block_item(&self, name: Symbol, ns: Ns) -> Option<usize> {
        self.item_scopes.iter().rev().find_map(|&(module, start)| {
            let scope = &self.items.def_map.scopes[module.index()];
            let names = match ns {
                Ns::Types => &scope.types,
                Ns::Values => &scope.values,
                Ns::Macros => &scope.macros,
            };
            (names.contains_key(&name)
                || self.items.def_map.failed_imports.contains(&(module, name)))
            .then_some(start)
        })
    }

    /// Whether `name` is a const parameter's as a value.
    fn is_const_param(&self, name: Symbol) -> bool {
        self.const_params.contains(&name) && self.block_item(name, Ns::Values).is_none()
    }

    /// Whether `name` is a generic parameter's as a type.
    fn is_generic_param(&self, name: Symbol) -> bool {
        self.generics.contains(&name) && self.block_item(name, Ns::Types).is_none()
    }

    /// The local `name` written with hygiene context `ctxt`: one bound
    /// with that context, or, for a token of a macro defined in this
    /// body, one in scope at the definition, as its tokens had there.
    fn lookup_local(&self, name: Symbol, ctxt: u32) -> Option<BindingId> {
        let mut ident = Ident::new(name, ctxt);
        let mut limit = usize::MAX;
        // Block items are unhygienic: they also shadow definition-site
        // locals of a macro called inside the block.
        let start = self.block_item(name, Ns::Values).unwrap_or(0);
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
        let body_expansion = types
            .is_none()
            .then(crate::item_tree::BodyExpansionGuard::enter);
        self.expansion_depth += 1;
        ExpansionScope {
            outer_file: std::mem::replace(&mut self.expansion_file, file),
            _types: types,
            _body_expansion: body_expansion,
        }
    }

    fn leave_expansion(&mut self, scope: ExpansionScope) {
        self.expansion_file = scope.outer_file;
        self.expansion_depth -= 1;
        drop(scope);
    }

    /// The file whose node identities `node` uses, if it was retained.
    fn syntax_file(&self, node: SyntaxNode<'_>) -> Option<FileId> {
        self.expansion_file
            .filter(|file| std::ptr::eq(node.tree(), self.items.files[file].parse.tree()))
            .or_else(|| {
                self.place
                    .filter(|p| p.retained && std::ptr::eq(node.tree(), p.tree))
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
        if (self.items).expansion_too_deep(self.module, self.expansion_depth) {
            self.error(
                node.text_range(),
                format!("recursion limit reached while expanding `{}!`", def.name),
            );
            return None;
        }
        let site = CallSite {
            read_text: crate::source::SourceDb::read_include_str,
            scope: self.macro_scope,
            local: &self.local_macros,
            items: self.items,
            krate: self.items.modules[self.module].krate,
            module: self.module,
            real_file: self.real_file(),
            outermost_call: None,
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
                included: cached.included.clone(),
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
            included: expansion.included,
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
            included,
        }) = self.expand(m.syntax(), Fragment::Expr)
        else {
            return Some(self.alloc_expr(Expr::Missing, range));
        };
        let root = parse.tree().root();
        let expr = root.children().find_map(ast::Expr::cast);
        let expansion = self.enter_expansion(m.syntax(), file);
        let id = if let Some(literal) = included {
            self.alloc_expr(Expr::Literal(Arc::unwrap_or_clone(literal)), range)
        } else if builtin == Some(crate::Builtin::Pin) {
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
                && !self
                    .place
                    .and_then(|p| p.function)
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
    /// expression may be the block's value, and is returned.
    fn lower_macro_stmts(&mut self, m: ast::MacroExpr<'_>, semicolon: bool) -> StmtExpansion {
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
        let tail = self.lower_stmts(root.syntax(), root.tail_expr());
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
                .is_some_and(|&n| self.is_generic_param(n)))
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
        if crate::item_tree::attrs(node).next().is_none() {
            return;
        }
        let attrs = crate::cfg::Attrs::new(crate::item_tree::attrs(node));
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
        // Parentheses and macro calls have the expression in them.
        let recorded = self.source_map.lint_nodes.last().is_some_and(|n| n.0 == id);
        if !recorded
            && (matches!(expr, ast::Expr::Literal(_)) || self.borrows_static(id))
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

    /// Whether `expr` borrows a static or a field of one, which type
    /// checking may lint.
    fn borrows_static(&self, expr: ExprId) -> bool {
        let mut place = match self.exprs[expr] {
            Expr::Ref { expr, .. } | Expr::MethodCall { receiver: expr, .. } => expr,
            _ => return false,
        };
        while let Expr::Field { expr, .. } = self.exprs[place] {
            place = expr;
        }
        matches!(self.exprs[place], Expr::Path(Res::Static(_)))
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
                if self.body_kind == BodyKind::Constant {
                    self.error(range, "return statement outside of function body");
                    // Control does not continue past it, wherever it leaves.
                    Expr::Break {
                        value,
                        target: None,
                    }
                } else {
                    Expr::Return { value }
                }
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
                let unwrapped_lhs = if bin.op_kind() == Some(BinaryOp::Assign(None)) {
                    bin.lhs().map(crate::item_tree::const_expr_root)
                } else {
                    None
                };
                if matches!(unwrapped_lhs, Some(ast::Expr::UnderscoreExpr(_))) {
                    let rhs = self.lower_opt(bin.rhs(), syntax);
                    let pat = self.alloc_pat(Pat::Wild, range);
                    self.source_map.assignment_patterns.insert(pat, ());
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
                if let Some(lhs) = unwrapped_lhs
                    && (matches!(
                        lhs,
                        ast::Expr::TupleExpr(_)
                            | ast::Expr::ArrayExpr(_)
                            | ast::Expr::CallExpr(_)
                            | ast::Expr::RecordExpr(_)
                    ) || matches!(&lhs, ast::Expr::PathExpr(p) if self.is_unit_ctor_path(p.path())))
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
                    Some(_) => Expr::RawRef {
                        mutable: r.mut_token().is_some(),
                        expr,
                    },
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
                    let ty = self.alloc_type(TypeRef::Const(Box::new(value)));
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
                self.is_generic_param(prefix)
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

    fn lower_block(&mut self, block: ast::BlockExpr<'_>) -> ExprId {
        if block.async_token().is_some() {
            let range = block.syntax().text_range();
            let scope = self.scopes.len();
            let loops = std::mem::take(&mut self.loops);
            let body_kind = std::mem::replace(&mut self.body_kind, BodyKind::Closure);
            let in_async = std::mem::replace(&mut self.in_async, true);
            let body = self.lower_block_inner(block);
            self.scopes.truncate(scope);
            self.loops = loops;
            self.body_kind = body_kind;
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
        if block.async_token().is_none()
            && let Some(token) = block.move_token()
        {
            self.unsupported(token.text_range(), "`move` blocks");
        }
        let is_const = block.const_token().is_some() && block.async_token().is_none();
        let (expr_start, binding_start) = (self.exprs.len(), self.bindings.len());
        let outer = is_const.then(|| {
            (
                std::mem::take(&mut self.loops),
                std::mem::replace(&mut self.body_kind, BodyKind::Constant),
                std::mem::replace(&mut self.in_async, false),
            )
        });
        // Reserve the target before lowering its body, just as for loops.
        // Push it after clearing outer loops for `const` blocks so a labeled
        // `const` block does not lose its own label.
        let target = self.loop_label(block.label()).map(|label| {
            let id = self.alloc_expr(Expr::Missing, syntax.text_range());
            self.loops.push((Some(label), id, true));
            id
        });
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
        let tail = self.lower_stmts(syntax, block.tail_expr()).tail();
        if target.is_some() {
            self.loops.pop();
        }
        if let Some(outer) = outer {
            (self.loops, self.body_kind, self.in_async) = outer;
        }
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
                    let else_branch = let_stmt
                        .let_else()
                        .map(|e| self.lower_opt_block(e.block_expr(), e.syntax()));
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
                        let expansion = self.lower_macro_stmts(m, semicolon);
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
                    if self.expansion_depth > 0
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
                ast::Expr::MacroExpr(m) if !macros::is_tail_expr_call(m.syntax()) => {
                    self.check_attrs(m.syntax());
                    self.lower_macro_stmts(m, false)
                }
                // A false `cfg` on what the call expands to removes the tail.
                expr @ ast::Expr::MacroExpr(_) => self
                    .lower_elidable_expr(expr)
                    .map_or(StmtExpansion::Empty, StmtExpansion::Expr),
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
        let outer = self.while_condition.replace(id);
        let condition = self.lower_condition(while_expr.condition(), syntax);
        self.while_condition = outer;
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
        if target.is_some() && target == self.while_condition {
            self.error(
                range,
                "`break` or `continue` with no label in the condition of a `while` loop",
            );
            return None;
        }
        if target.is_none() {
            let place = match self.body_kind {
                BodyKind::Closure => "inside of a closure",
                BodyKind::Function | BodyKind::Constant => "outside of a loop",
            };
            self.error(range, format!("`{keyword}` {place}"));
        }
        target
    }

    /// Reports the names one parameter binds, those after the first `bound`
    /// bindings in scope, that a parameter before it binds: one after the
    /// first `start`.
    fn check_duplicate_params(&mut self, start: usize, bound: usize) {
        let duplicates: Vec<_> = self.scopes.names_shadowing(start, bound).collect();
        for (name, duplicate) in duplicates {
            let pat = self.pats.iter().find_map(|(id, pat)| {
                matches!(pat, Pat::Bind { binding, .. } if *binding == duplicate).then_some(id)
            });
            let range = pat.and_then(|pat| self.source_map.pats.get(pat)).copied();
            self.error(
                range.unwrap_or_default(),
                format!("identifier `{name}` is bound more than once in this parameter list"),
            );
        }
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
        let body_kind = std::mem::replace(&mut self.body_kind, BodyKind::Closure);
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
            self.check_duplicate_params(scope, checkpoint);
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
        self.body_kind = body_kind;
        self.in_async = in_async;
        let (params, body, ret) = if is_async {
            let mut params: Vec<_> = self.pat_scratch.drain(params_start..).collect();
            let statements = self.async_parameter_bindings(&mut params, range);
            let body = self.async_future(statements, body, ret, Some(is_move), range);
            (self.lists.alloc(params), body, None)
        } else {
            (
                self.lists.alloc(self.pat_scratch.drain(params_start..)),
                body,
                ret,
            )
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
}
