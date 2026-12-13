//! Constants, statics, anonymous constants, and body-local item collection.

use super::*;

impl Collector<'_> {
    /// The items declared in the blocks of `owner`'s body at `node` in
    /// `ctx.file`. Each block with items
    /// becomes a module inside `ctx.module`.
    pub(super) fn collect_body_items(&mut self, ctx: Ctx, node: NodeId, owner: BodyOwner) {
        let shared = self.db.shared(ctx.file);
        let node = shared.parse.tree().node(node);
        // Most bodies have no items: they are found without a walk.
        if shared.body_syntax().map_or_else(
            || {
                node.descendants()
                    .any(|n| crate::body_syntax::needs_collection(n.kind()))
            },
            |index| index.collects(node),
        ) {
            self.collect_body_node(ctx, node, Some(owner));
        }
    }

    pub(super) fn block_has_items(block: SyntaxNode<'_>) -> bool {
        block.children().any(|child| {
            is_item_kind(child.kind())
                || child.kind() == SyntaxKind::MACRO_EXPR
                || child.children().any(|node| {
                    node.kind() == SyntaxKind::MACRO_EXPR && !macros::is_macro_rules(node)
                })
        })
    }

    /// Block `node`'s items, in a module of their own, then those of the
    /// blocks inside it. A `macro_rules!` statement defines a macro for
    /// the items and blocks after it.
    pub(super) fn collect_block(&mut self, ctx: Ctx, node: NodeId, owner: Option<BodyOwner>) {
        let shared = self.db.shared(ctx.file);
        let tree = shared.parse.tree();
        let block = tree.node(node);
        let ctx = if Self::block_has_items(block) {
            let (dir, dir_kind) = self.module_dir(ctx);
            let dir = path_attribute_dir(dir, dir_kind).to_path_buf();
            let function = owner.and_then(BodyOwner::function);
            let parent = &self.items.modules[ctx.module];
            let outer = function.map_or(kw::Empty, |f| self.items.functions[f].name);
            let count = self.block_counts.entry(function).or_default();
            let index = *count;
            *count += 1;
            let module = self.items.alloc_module(Module {
                name: Symbol::intern(&format!("{outer}.{index}")),
                parent: Some(ctx.module),
                krate: parent.krate,
                file: ctx.file,
                dir,
                vis: Visibility::Module(ctx.module),
                def_range: TextRange::empty(0),
                block: Some(Block { function, node }),
            });
            self.module_dir_kinds.insert(module, ModuleDirKind::Block);
            self.items.block_modules.insert((ctx.file, node), module);
            Ctx {
                module,
                file: ctx.file,
            }
        } else {
            ctx
        };
        self.precollect_imports(ctx, block.children().map(|child| child.id()));
        let outer_scope = self.macro_scope;
        for child in block.children() {
            self.collect_body_node(ctx, child, owner);
        }
        self.macro_scope = outer_scope;
    }

    /// Walk expressions without crossing item or block scopes. Retained macro
    /// expansions collect items through the same path as written block items.
    pub(super) fn collect_body_node(
        &mut self,
        ctx: Ctx,
        node: SyntaxNode<'_>,
        owner: Option<BodyOwner>,
    ) {
        if self
            .db
            .file(ctx.file)
            .body_syntax()
            .is_some_and(|index| !index.needs_walk(node))
        {
            return;
        }
        if is_item_kind(node.kind()) {
            let _file = TypesFile::enter(ctx.file);
            self.collect_scoped_item(ctx, node);
            return;
        }
        if !item_enabled(node, &mut Vec::new()) {
            return;
        }
        if node.kind() == SyntaxKind::BLOCK_EXPR {
            self.collect_block(ctx, node.id(), owner);
            return;
        }
        if node.kind() == SyntaxKind::CALL_EXPR
            && let Some(BodyOwner::Function(function)) = owner
            && let Some(call) = ast::CallExpr::cast(node)
            && matches!(call.expr(), Some(ast::Expr::PathExpr(_)))
            && call
                .arg_list()
                .is_some_and(|args| args.args().any(|arg| is_anon_const(const_expr_root(arg))))
        {
            self.legacy_calls.push(LegacyCall {
                ctx,
                node: node.id(),
                function,
                macro_scope: self.macro_scope,
            });
        }
        if node.kind() == SyntaxKind::MACRO_TYPE
            && self
                .items
                .body_expansions
                .contains_key(&(ctx.file, node.id()))
        {
            return;
        }
        if matches!(node.kind(), SyntaxKind::MACRO_EXPR | SyntaxKind::MACRO_TYPE) {
            if macros::is_macro_rules(node) {
                let start = self.items.diagnostics.len();
                let previous = self.macro_scope;
                self.define_macro(ctx, node, false, false);
                if self.macro_scope != previous
                    && self.items.diagnostics.len() == start
                    && let Some(scope) = self.macro_scope
                {
                    self.items.body_macro_definitions.insert(
                        (ctx.file, node.id()),
                        self.items.macro_scopes[scope]
                            .def
                            .expect("body macro definition"),
                    );
                }
                self.items.diagnostics.truncate(start);
                return;
            }
            if (self.items).expansion_too_deep(ctx.module, self.expansion_depth) {
                return;
            }
            let Some(path) = node.children().find_map(ast::Path::cast) else {
                return;
            };
            let Ok(macros::Resolved::Def(id)) =
                macros::resolve::<()>(self.items, path, &[], self.macro_scope, ctx.module)
            else {
                self.pending_body_macros.push(PendingBodyMacro {
                    ctx,
                    node: node.id(),
                    owner,
                    scope: self.macro_scope,
                    depth: self.expansion_depth,
                });
                return;
            };
            let def = self.items.macros[id].clone();
            let fragment = if node.kind() == SyntaxKind::MACRO_TYPE {
                flux_syntax::parser::Fragment::Type
            } else if !def
                .kind
                .builtin()
                .is_some_and(crate::Builtin::lowers_as_expr)
                && !macros::is_tail_expr_call(node)
                && node.parent().is_some_and(|p| {
                    matches!(p.kind(), SyntaxKind::EXPR_STMT)
                        || (matches!(p.kind(), SyntaxKind::BLOCK_EXPR | SyntaxKind::MACRO_STMTS)
                            && !node.children().any(|c| c.kind() == SyntaxKind::ATTR))
                })
            {
                flux_syntax::parser::Fragment::Stmts
            } else {
                flux_syntax::parser::Fragment::Expr
            };
            let site = self.macro_call_site(ctx);
            let mut diagnostics = Vec::new();
            let Some(expansion) = macros::expand(&def, node, &site, fragment, &mut diagnostics)
            else {
                return;
            };
            // Unsuccessful or diagnostic-bearing expansions are lowered normally,
            // where their errors are reported once with the body context.
            if !diagnostics.is_empty() {
                return;
            }
            self.record_macro_path(ctx, path, id);
            let Some(file) = self.add_macro_source(
                ctx.file,
                node.text_range(),
                expansion.parse,
                expansion.included_path,
            ) else {
                return;
            };
            self.items
                .expansion_sites
                .insert(file, (ctx.file, node.id()));
            self.items.body_expansions.insert(
                (ctx.file, node.id()),
                BodyExpansion {
                    definition: id,
                    file,
                    ctxts: expansion.ctxts,
                    fragment,
                    asm: expansion.asm,
                    included: expansion.included,
                    anon_consts: false,
                },
            );
            if let Some(owner) = owner {
                self.body_expansion_consts.push(BodyExpansionConsts {
                    ctx: Ctx { file, ..ctx },
                    call: (ctx.file, node.id()),
                    owner,
                    macro_scope: self.macro_scope,
                });
            }
            let shared = self.db.shared(file);
            self.items.insert_file(file, Arc::clone(&shared));
            self.expansion_depth += 1;
            self.collect_body_node(Ctx { file, ..ctx }, shared.parse.tree().root(), owner);
            self.expansion_depth -= 1;
            return;
        }
        for child in node.children() {
            self.collect_body_node(ctx, child, owner);
        }
    }

    /// The anonymous constants of retained body expansions, in the scope of
    /// their owning item and numbered after its written anonymous constants.
    pub(super) fn collect_body_expansion_consts(&mut self) {
        if self.body_expansion_consts.is_empty() {
            return;
        }
        let mut counts = rustc_hash::FxHashMap::default();
        for (_, konst) in self.items.consts.iter() {
            if let Some(anon) = konst.anon {
                let count = counts.entry(anon.item).or_insert(0);
                *count = (*count).max(anon.index + 1);
            }
        }
        for pending in std::mem::take(&mut self.body_expansion_consts) {
            let (owner, generics, item) = match pending.owner {
                BodyOwner::Function(id) => {
                    let function = &self.items.functions[id];
                    (function.owner, Some(&function.generics), function.name)
                }
                BodyOwner::Const(id) => {
                    let konst = &self.items.consts[id];
                    (konst.owner, None, konst.name.unwrap_or(kw::Empty))
                }
            };
            let owner_generics = self.items.owner_generics(owner);
            let generic_self = owner.is_some_and(|owner| self.anon_self_is_generic(owner));
            let generics = owner_generics
                .into_iter()
                .chain(generics)
                .flat_map(|g| g.params.iter().map(|p| (p.name, p.is_const())))
                .collect();
            let mut scope = AnonScope {
                self_adt: None,
                module: pending.ctx.module,
                owner: owner.filter(|_| !generic_self),
                generics,
                generic_self,
                function: pending.owner.function(),
                item,
            };
            let shared = self.db.shared(pending.ctx.file);
            let start = self.items.diagnostics.len();
            let old_scope = std::mem::replace(&mut self.macro_scope, pending.macro_scope);
            let root = shared.parse.tree().root();
            if may_have_anon_consts(root) {
                self.anon_walk(pending.ctx.file, root, &mut scope, &mut counts);
            }
            self.macro_scope = old_scope;
            self.tag(start, pending.ctx.file);
            if let Some(expansion) = self.items.body_expansions.get_mut(&pending.call) {
                expansion.anon_consts = true;
            }
        }
    }

    /// Legacy intrinsic arguments use the existing checked constant-expression
    /// pipeline, including retained body-macro expansions. Runtime arguments
    /// and explicit turbofish calls never allocate a legacy constant.
    pub(super) fn collect_legacy_consts(&mut self) {
        use crate::def_map::{Def, Ns, Resolved};
        if self.legacy_calls.is_empty() {
            return;
        }
        let mut counts = rustc_hash::FxHashMap::default();
        for (_, konst) in self.items.consts.iter() {
            if let Some(anon) = konst.anon {
                let count = counts.entry(anon.item).or_insert(0);
                *count = (*count).max(anon.index + 1);
            }
        }
        for pending in std::mem::take(&mut self.legacy_calls) {
            // Callee paths can contain ordinary anonymous const arguments even
            // when this call does not use a legacy intrinsic. Retain their
            // source file just as the initial item collection does.
            let _file = TypesFile::enter(pending.ctx.file);
            let shared = self.db.shared(pending.ctx.file);
            let node = shared.parse.tree().node(pending.node);
            let Some(call) = ast::CallExpr::cast(node) else {
                continue;
            };
            let Some(ast::Expr::PathExpr(callee)) = call.expr() else {
                continue;
            };
            let Some(path) = callee.path().and_then(|p| lower_path(p, &mut Vec::new())) else {
                continue;
            };
            let Ok(Resolved::Def(Def::Function(callee))) =
                self.items.resolve(pending.ctx.module, &path, Ns::Values)
            else {
                continue;
            };
            let callee = &self.items.functions[callee];
            let positions = &callee.legacy_const_generics;
            if positions.is_empty() {
                continue;
            }
            let function = &self.items.functions[pending.function];
            if let Some(name) = path.as_name() {
                let mut file = pending.ctx.file;
                let mut at = node.text_range().start();
                let mut shadowed = false;
                loop {
                    let tree = self.db.shared(file);
                    let mut locals = Vec::new();
                    let scope = if file == function.loc.file {
                        tree.parse.tree().node(function.node)
                    } else {
                        tree.parse.tree().root()
                    };
                    crate::lower::visible_bindings(scope, at, &mut locals);
                    if locals.iter().any(|local| *local == name.as_str()) {
                        shadowed = true;
                        break;
                    }
                    if file == function.loc.file {
                        break;
                    }
                    let Some((&(parent, call), _)) = self
                        .items
                        .body_expansions
                        .iter()
                        .find(|(_, expansion)| expansion.file == file)
                    else {
                        break;
                    };
                    file = parent;
                    at = self
                        .db
                        .shared(parent)
                        .parse
                        .tree()
                        .node(call)
                        .text_range()
                        .start();
                }
                if shadowed {
                    continue;
                }
            }
            let args: Vec<_> = call
                .arg_list()
                .into_iter()
                .flat_map(|list| list.args())
                .filter(|arg| item_enabled(arg.syntax(), &mut Vec::new()))
                .collect();
            if args.len() != callee.params.len() + positions.len() {
                continue;
            }
            let constants: Vec<_> = positions
                .iter()
                .map(|&position| const_expr_root(args[position as usize]))
                .filter(|&expr| {
                    is_anon_const(expr)
                        && !self
                            .items
                            .anon_consts
                            .contains_key(&(pending.ctx.file, expr.syntax().id()))
                })
                .collect();
            if constants.is_empty() {
                continue;
            }
            let owner_generics = self.items.owner_generics(function.owner);
            let generics = owner_generics
                .into_iter()
                .chain(Some(&function.generics))
                .flat_map(|g| g.params.iter().map(|p| (p.name, p.is_const())))
                .collect();
            let scope = AnonScope {
                self_adt: None,
                module: pending.ctx.module,
                owner: function.owner,
                generics,
                generic_self: function
                    .owner
                    .is_some_and(|owner| self.anon_self_is_generic(owner)),
                function: Some(pending.function),
                item: function.name,
            };
            let start = self.items.diagnostics.len();
            let old_scope = self.macro_scope;
            self.macro_scope = pending.macro_scope;
            for expr in constants {
                self.anon_const(pending.ctx.file, expr, AnonUse::Arg, &scope, &mut counts);
            }
            self.macro_scope = old_scope;
            self.tag(start, pending.ctx.file);
        }
    }

    /// Expanded associated items are outside their owner's original syntax tree.
    /// Collect their const expressions with the same owner restrictions.
    pub(super) fn collect_assoc_anon_consts(
        &mut self,
        ctx: Ctx,
        owner: AssocOwner,
        nodes: &[NodeId],
    ) {
        let owner = match owner {
            AssocOwner::Impl(id, _) => Owner::Impl(id),
            AssocOwner::Trait(id) => Owner::Trait(id),
            AssocOwner::Extern(_) => {
                for &node in nodes {
                    self.collect_anon_consts(ctx, node);
                }
                return;
            }
        };
        let generics = self
            .items
            .owner_generics(Some(owner))
            .expect("associated owner has generics");
        let generic_self = self.anon_self_is_generic(owner);
        let mut scope = AnonScope {
            self_adt: None,
            module: ctx.module,
            owner: (!generic_self).then_some(owner),
            generics: generics
                .params
                .iter()
                .map(|param| (param.name, param.is_const()))
                .collect(),
            generic_self,
            function: None,
            item: kw::Empty,
        };
        let shared = self.db.shared(ctx.file);
        let mut counts = rustc_hash::FxHashMap::default();
        for &node in nodes {
            self.anon_walk(
                ctx.file,
                shared.parse.tree().node(node),
                &mut scope,
                &mut counts,
            );
        }
    }

    pub(super) fn anon_self_is_generic(&self, owner: Owner) -> bool {
        let Owner::Impl(imp) = owner else {
            return true;
        };
        let imp = &self.items.impls[imp];
        // An impl can take parameters in its trait arguments while implementing
        // the trait for a concrete type such as `u32` or `&'static str`.
        mentions_params(&imp.self_ty, &imp.generics, false)
    }

    /// Allocates the anonymous constants of item `node` (array lengths,
    /// repeat counts and const generic arguments written as expressions
    /// other than literals and paths), its associated items' and its
    /// body's, but not those of items inside it, which are collected on
    /// their own. Uses of generic parameters in them are rustc's errors,
    /// and they get none.
    pub(super) fn collect_anon_consts(&mut self, ctx: Ctx, node: NodeId) {
        let shared = self.db.shared(ctx.file);
        let tree = shared.parse.tree();
        let root = tree.node(node);
        if !may_have_anon_consts(root) {
            return;
        }
        let mut scope = AnonScope {
            self_adt: None,
            module: ctx.module,
            owner: None,
            generics: Vec::new(),
            generic_self: false,
            function: None,
            item: kw::Empty,
        };
        let mut counts = rustc_hash::FxHashMap::default();
        self.anon_walk(ctx.file, root, &mut scope, &mut counts);
    }

    pub(super) fn anon_walk(
        &mut self,
        file: FileId,
        node: SyntaxNode<'_>,
        scope: &mut AnonScope,
        counts: &mut rustc_hash::FxHashMap<Symbol, u32>,
    ) {
        let kind = node.kind();
        if self.replaced_assoc_items.contains(&(file, node.id()))
            || !item_enabled(node, &mut Vec::new())
        {
            return;
        }
        let outer = scope.enter();
        if is_item_kind(kind) {
            // Named nested items do not inherit an outer declaration's Self.
            scope.self_adt = self.adt_ids.get(&(file, node.id())).copied();
            if scope.self_adt.is_some() {
                scope.owner = None;
                scope.generic_self = false;
            }
            if let Some(list) = node
                .children()
                .find(|c| c.kind() == SyntaxKind::GENERIC_PARAM_LIST)
                .and_then(ast::GenericParamList::cast)
            {
                for param in list.generic_params() {
                    if !item_enabled(param.syntax(), &mut Vec::new()) {
                        continue;
                    }
                    let (name, is_const) = match param {
                        ast::GenericParam::TypeParam(p) => (p.name(), false),
                        ast::GenericParam::ConstParam(p) => (p.name(), true),
                        ast::GenericParam::LifetimeParam(_) => {
                            if scope.self_adt.is_some() {
                                scope.generic_self = true;
                            }
                            continue;
                        }
                    };
                    if let Some(name) = name {
                        scope.generics.push((Symbol::intern(name.text()), is_const));
                        if kind == SyntaxKind::TRAIT || scope.self_adt.is_some() {
                            scope.generic_self = true;
                        }
                    }
                }
            }
            if let Some(name) = node
                .children()
                .find(|c| c.kind() == SyntaxKind::NAME)
                .map(|n| Symbol::intern(n.text().trim()))
                && scope.item == kw::Empty
            {
                scope.item = name;
            }
            match kind {
                SyntaxKind::FN => {
                    scope.function = self.fn_ids.get(&(file, node.id())).copied();
                    if let Some(f) = scope.function {
                        scope.item = self.items.functions[f].name;
                    }
                }
                SyntaxKind::IMPL => {
                    let owner = self
                        .impl_ids
                        .get(&(file, node.id()))
                        .map(|&imp| Owner::Impl(imp));
                    scope.generic_self = owner.is_none_or(|owner| self.anon_self_is_generic(owner));
                    scope.owner = owner.filter(|_| !scope.generic_self);
                }
                SyntaxKind::TRAIT => scope.generic_self = true,
                _ => {}
            }
        }
        if kind == SyntaxKind::MACRO_TYPE
            && let Some(expansion) = self.items.body_expansions.get(&(file, node.id()))
            && expansion.anon_consts
        {
            let expanded = expansion.file;
            let shared = self.db.shared(expanded);
            self.anon_walk(expanded, shared.parse.tree().root(), scope, counts);
            scope.leave(outer);
            return;
        }
        match kind {
            SyntaxKind::BLOCK_EXPR => {
                // Ordinary body collection has already handled blocks in
                // expressions. Signature types can also contain constant
                // blocks, which need the same lexical item collection.
                if !self.items.block_modules.contains_key(&(file, node.id()))
                    && Self::block_has_items(node)
                {
                    let _file = TypesFile::enter(file);
                    self.collect_block(
                        Ctx {
                            module: scope.module,
                            file,
                        },
                        node.id(),
                        scope.function.map(BodyOwner::Function),
                    );
                }
                if let Some(&module) = self.items.block_modules.get(&(file, node.id())) {
                    scope.module = module;
                }
            }
            SyntaxKind::ARRAY_TYPE => {
                if let Some(expr) = ast::ArrayType::cast(node).and_then(|a| a.expr()) {
                    self.anon_const(file, expr, AnonUse::Len, scope, counts);
                }
            }
            SyntaxKind::ARRAY_EXPR => {
                if let Some(array) = ast::ArrayExpr::cast(node)
                    && array.semicolon_token().is_some()
                    && let Some(expr) = array.exprs().nth(1)
                    && !matches!(const_expr_root(expr), ast::Expr::UnderscoreExpr(_))
                {
                    self.anon_const(file, expr, AnonUse::Repeat, scope, counts);
                }
            }
            SyntaxKind::CONST_ARG => {
                if let Some(expr) = ast::ConstArg::cast(node).and_then(|a| a.expr()) {
                    self.anon_const(file, expr, AnonUse::Arg, scope, counts);
                }
            }
            _ => {}
        }
        // Associated items and those of `extern` blocks are this item's;
        // others are collected on their own.
        let own_items = matches!(
            kind,
            SyntaxKind::ASSOC_ITEM_LIST | SyntaxKind::EXTERN_ITEM_LIST
        );
        for child in node.children() {
            if is_item_kind(child.kind()) && !own_items {
                continue;
            }
            self.anon_walk(file, child, scope, counts);
        }
        scope.leave(outer);
    }

    /// The anonymous constant of `expr`, used as `what`, if it is one
    /// and does not use generic parameters (reported).
    pub(super) fn anon_const(
        &mut self,
        file: FileId,
        expr: ast::Expr<'_>,
        what: AnonUse,
        scope: &AnonScope,
        counts: &mut rustc_hash::FxHashMap<Symbol, u32>,
    ) {
        let expr = const_expr_root(expr);
        if (what == AnonUse::Arg && super::super::negative_const_arg(expr).is_some())
            || !is_anon_const(expr)
            || self
                .items
                .anon_consts
                .contains_key(&(file, expr.syntax().id()))
        {
            return;
        }
        let range = expr.syntax().text_range();
        let count = counts.entry(scope.item).or_default();
        let index = *count;
        *count += 1;
        let diagnostics = &mut self.items.diagnostics;
        let mut generic = false;
        let mut depends = false;
        // A generic can name a bare argument or qualify a path. The final
        // segment of `usize::MAX` belongs to `usize`, even in a scope
        // declaring `const MAX`. Token trees have no parsed paths until
        // expansion, where the constant body's lowering checks them.
        for path in expr.syntax().descendants().filter_map(ast::Path::cast) {
            if path.qualifier().is_some() {
                continue;
            }
            let Some(segment) = path.segment() else {
                continue;
            };
            let Some(name) = segment.name_ref() else {
                continue;
            };
            if segment.leading_colons().is_some() {
                continue;
            }
            let range = name.syntax().text_range();
            if name.text() == "Self" && scope.generic_self {
                diagnostics.push(Diagnostic::new(
                    range,
                    "generic `Self` types are currently not permitted in anonymous constants",
                ));
                generic = true;
                continue;
            }
            let Some(&(_, is_const)) = scope
                .generics
                .iter()
                .rev()
                .find(|(generic, _)| generic.as_str() == name.text())
            else {
                continue;
            };
            generic = true;
            // A repeat count may name type parameters, as rustc allows
            // for compatibility. Its value then depends on them.
            if what == AnonUse::Repeat && !is_const {
                depends = true;
                continue;
            }
            diagnostics.push(Diagnostic::new(
                range,
                "generic parameters may not be used in const operations",
            ));
        }
        if depends {
            diagnostics.push(Diagnostic::new(
                range,
                "constant expression depends on a generic parameter",
            ));
        }
        if generic {
            return;
        }
        let ty = match what {
            AnonUse::Arg => TypeRef::Infer,
            AnonUse::Len | AnonUse::Repeat => TypeRef::Path(Path::single(sym::usize)),
        };
        let konst = self.items.consts.alloc(Const {
            name: None,
            ty,
            ty_range: range,
            loc: ItemLoc {
                module: scope.module,
                file,
                vis: Visibility::Public,
            },
            owner: scope.owner,
            node: expr.syntax().id(),
            has_body: true,
            def_range: range,
            item_range: range,
            discriminant: None,
            is_static: None,
            extern_symbol: None,
            export_symbol: None,
            link_section: None,
            used: false,
            specialization: false,
            anon: Some(AnonConst {
                self_adt: scope.self_adt,
                function: scope.function,
                item: scope.item,
                index,
                is_arg: what == AnonUse::Arg,
            }),
            macro_scope: self.macro_scope,
        });
        self.items
            .anon_consts
            .insert((file, expr.syntax().id()), konst);
    }

    pub(super) fn collect_const(
        &mut self,
        ctx: Ctx,
        c: ast::Const<'_>,
        owner: Option<Owner>,
    ) -> Option<ConstId> {
        let is_core = self.items.is_core(ctx.module);
        let mut specialization = false;
        let attrs = crate::cfg::Attrs::new(c.attrs());
        for attr in attrs.iter() {
            if is_core && attr_name(attr) == Some("rustc_specialization") {
                specialization = true;
            } else {
                check_attr(attr, &mut self.items.diagnostics);
            }
        }
        let vis = self.item_visibility(ctx, c.visibility(), owner);
        let name = c.name();
        let name_end = name
            .map(|n| n.syntax().text_range().end())
            .or_else(|| c.underscore_token().map(|t| t.text_range().end()))?;
        let diagnostics = &mut self.items.diagnostics;
        let ty = match c.ty() {
            Some(ty) => {
                let mut ty = lower_type(Some(ty), diagnostics);
                let site = ImplTraitSite::NotAllowed("const types");
                reject_impl_trait(&mut ty, site, diagnostics);
                ty
            }
            None => {
                diagnostics.push(Diagnostic::new(
                    TextRange::empty(name_end),
                    "missing type for `const` item",
                ));
                TypeRef::Error
            }
        };

        let has_body = c.body().is_some();
        let def_start = def_start(c.syntax());
        let header_end = c.ty().map_or(name_end, |t| t.syntax().text_range().end());
        let item_range = TextRange::new(def_start, c.syntax().text_range().end());
        if !has_body {
            let message = match owner {
                Some(Owner::Trait(_)) => None,
                Some(Owner::Impl(_)) => Some("associated constant in `impl` without body"),
                None => Some("free constant item without body"),
            };
            if let Some(message) = message {
                diagnostics.push(Diagnostic::new(item_range, message));
            }
        }
        let id = self.items.consts.alloc(Const {
            name: name.map(|n| Symbol::intern(n.text())),
            ty,
            ty_range: c
                .ty()
                .map_or(TextRange::empty(name_end), |t| t.syntax().text_range()),
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            owner,
            node: c.syntax().id(),
            has_body,
            def_range: TextRange::new(def_start, header_end),
            item_range,
            discriminant: None,
            anon: None,
            is_static: None,
            extern_symbol: None,
            export_symbol: None,
            link_section: None,
            used: false,
            specialization,
            macro_scope: self.macro_scope,
        });
        if let Some(body) = c.body() {
            self.collect_body_items(ctx, body.syntax().id(), BodyOwner::Const(id));
        }
        Some(id)
    }

    /// `static X: T = v;` or `static mut X: T = v;`.
    pub(super) fn collect_static(&mut self, ctx: Ctx, st: ast::Static<'_>, foreign: bool) {
        let edition = self.items.edition(ctx.module);
        let vis = self.visibility(ctx, st.visibility());
        let Some(name) = st.name() else {
            return;
        };
        let name_end = name.syntax().text_range().end();
        let mut pending = Vec::new();
        let diagnostics = &mut pending;
        let attrs = crate::cfg::Attrs::new(st.attrs());
        diagnostics.extend(
            attrs
                .errors
                .iter()
                .map(|(range, message)| Diagnostic::new(*range, message.clone())),
        );
        let symbol = Symbol::intern(name.text());
        let mut extern_symbol = foreign.then_some(symbol);
        let mut export_symbol = None;
        let mut link_section = None;
        let mut used = false;
        let mut global_allocator = None;
        let mut saw_link_name = false;
        for attr in attrs.iter() {
            if attr_name(attr) == Some("global_allocator")
                || self.resolves_builtin_attr(ctx.module, attr, macros::Builtin::GlobalAllocator)
            {
                let range = attr.syntax().text_range();
                if foreign || !super::super::attributes::bare_attr(attr) {
                    diagnostics.push(Diagnostic::new(
                        range,
                        "expected a bare `global_allocator` on a defined static",
                    ));
                } else if global_allocator.replace(range).is_some() {
                    diagnostics.push(Diagnostic::new(
                        range,
                        "multiple global allocator attributes",
                    ));
                }
                continue;
            }
            match attr_name(attr) {
                Some("export_name") if !foreign => {
                    let site = self.macro_call_site(ctx);
                    export_symbol =
                        super::super::attributes::export_name_attr(attr, &site, diagnostics)
                            .or(export_symbol);
                }
                Some("no_mangle") if !foreign => {
                    let meta = attr.meta().expect("named attribute");
                    let range = attr.syntax().text_range();
                    if edition == flux_syntax::Edition::E2024 && meta.unsafe_token().is_none() {
                        diagnostics.push(Diagnostic::new(
                            range,
                            "unsafe attribute used without unsafe",
                        ));
                    }
                    if meta.token_tree().is_some() || meta.eq_token().is_some() {
                        diagnostics.push(Diagnostic::new(
                            range,
                            "malformed `no_mangle` attribute input",
                        ));
                    } else {
                        export_symbol = Some(symbol);
                    }
                }
                Some("link_section") if !foreign => {
                    link_section = super::super::attributes::link_section_attr(attr, diagnostics)
                        .or(link_section);
                }
                Some("used") if !foreign => {
                    let meta = attr.meta().expect("named attribute");
                    if meta.token_tree().is_some()
                        || meta.eq_token().is_some()
                        || meta.unsafe_token().is_some()
                    {
                        diagnostics.push(Diagnostic::new(
                            attr.syntax().text_range(),
                            "expected bare `used` attribute",
                        ));
                    } else {
                        used = true;
                    }
                }
                Some("link_name") => {
                    let site = self.macro_call_site(ctx);
                    let name =
                        super::super::attributes::link_name_attr(attr, Some(&site), diagnostics);
                    if foreign && !saw_link_name {
                        saw_link_name = true;
                        extern_symbol = name.or(extern_symbol);
                    }
                }
                _ => check_attr(attr, diagnostics),
            }
        }
        let ty = match st.ty() {
            Some(ty) => {
                let mut ty = lower_type(Some(ty), diagnostics);
                let site = ImplTraitSite::NotAllowed("static types");
                reject_impl_trait(&mut ty, site, diagnostics);
                ty
            }
            None => {
                diagnostics.push(Diagnostic::new(
                    TextRange::empty(name_end),
                    "missing type for `static` item",
                ));
                TypeRef::Error
            }
        };
        let has_body = st.body().is_some();
        let def_start = def_start(st.syntax());
        let header_end = st.ty().map_or(name_end, |t| t.syntax().text_range().end());
        let item_range = TextRange::new(def_start, st.syntax().text_range().end());
        if !has_body && !foreign {
            diagnostics.push(Diagnostic::new(item_range, "free static item without body"));
        }
        if foreign {
            if has_body {
                diagnostics.push(Diagnostic::new(
                    item_range,
                    "foreign statics cannot have initializers",
                ));
            }
            if st
                .syntax()
                .children_with_tokens()
                .any(|e| matches!(e, flux_syntax::SyntaxElement::Token(t) if t.text() == "safe"))
            {
                unsupported(diagnostics, item_range, "safe foreign statics");
            }
        }
        self.items.diagnostics.extend(pending);
        let id = self.items.consts.alloc(Const {
            name: Some(symbol),
            ty,
            ty_range: st
                .ty()
                .map_or(TextRange::empty(name_end), |t| t.syntax().text_range()),
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            owner: None,
            node: st.syntax().id(),
            has_body,
            def_range: TextRange::new(def_start, header_end),
            item_range,
            discriminant: None,
            anon: None,
            is_static: Some(st.mut_token().is_some()),
            extern_symbol,
            export_symbol,
            link_section,
            used,
            specialization: false,
            macro_scope: self.macro_scope,
        });
        if let Some(body) = st.body() {
            self.collect_body_items(ctx, body.syntax().id(), BodyOwner::Const(id));
        }
        if let Some(range) = global_allocator
            && has_body
        {
            if st.mut_token().is_some() {
                self.items.diagnostics.push(Diagnostic::new(
                    range,
                    "the global allocator must be an immutable static",
                ));
            } else {
                self.make_global_allocator(ctx, id, symbol, range);
            }
        }
    }
}
