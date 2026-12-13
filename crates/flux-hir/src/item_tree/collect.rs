//! File and macro item collection, followed by derives and constructors.
mod adts;
mod consts;
mod global_allocator;
mod macro_items;
mod modules;
mod panic_handler;
mod proc_macros;
mod test_harness;
use super::{
    Abi, AnonConst, Arc, AstNode, Block, BodyExpansion, Bound, Const, ConstId, CrateData, CrateId,
    Defaults, Derive, Diagnostic, Discriminant, FIELD_TYPES, Field, FileId, FsPath, Function,
    FunctionId, GenericArgs, GenericParam, Generics, IN_BOUNDS, Impl, ImplId, ImplParams,
    ImplTraitSite, ImplType, ItemLoc, ItemTree, LifetimeRef, LoadedCrates, MacroDef, MacroId,
    MacroImport, MacroScopeId, Module, ModuleId, NodeId, Owner, Param, ParamKind, Path, PathAnchor,
    PathBuf, RECURSION_LIMIT, Relaxed, SourceDb, Struct, StructId, StructKind, Symbol, SyntaxKind,
    SyntaxNode, TextRange, Trait, TraitId, TraitType, TypeAlias, TypeOutlives, TypeRef, TypesFile,
    Use, UseKind, Variant, Visibility, WherePredicate, ast, attr_name, check_attr, check_attrs,
    check_inert_attrs, check_inner_attrs, collect_generics, collect_impl_generics, collect_opaques,
    const_expr_root, core_path, def_start, derive_attr, desugar_impl_params, discriminant_value,
    enum_repr, expand_types, function_abi, generic_in_discriminant, int_range, is_anon_const,
    is_item_kind, item_enabled, item_enabled_with_test_context, kw, lang_attr, lower_bound_type,
    lower_bounds, lower_lifetime, lower_path, lower_type, macros, mentions_params,
    non_exhaustive_attr, on_unimplemented_attr, param_projections, reject_impl_trait,
    reject_impl_trait_in_path, repr_attr, struct_repr, sym, target_feature_attr,
    target_feature_inline, unsupported, with_macro_types,
};

/// Associated definitions may place predicates before or after the RHS. Keep
/// both sets in the same family-local scope, including their source ranges.
fn associated_generics(t: ast::TypeAlias<'_>, diagnostics: &mut Vec<Diagnostic>) -> Generics {
    let mut clauses = t.where_clauses();
    let mut generics = collect_generics(
        t.generic_param_list(),
        clauses.next(),
        Defaults::No,
        diagnostics,
    );
    for clause in clauses {
        let more = collect_generics(None, Some(clause), Defaults::No, diagnostics);
        let mut predicates = generics.predicates.into_vec();
        predicates.extend(more.predicates);
        generics.predicates = predicates.into();
        let mut outlives = generics.outlives.into_vec();
        outlives.extend(more.outlives);
        generics.outlives = outlives.into();
        let mut type_outlives = generics.type_outlives.into_vec();
        type_outlives.extend(more.type_outlives);
        generics.type_outlives = type_outlives.into();
    }
    generics
}

impl ItemTree {
    /// Continues a checked crate's declarations with one ordinary function.
    /// The caller verifies the suffix syntax and that the new name cannot
    /// change resolution in existing items or imports. The temporary source
    /// keeps all prefix node IDs, even if a body edit precedes the addition.
    pub fn with_appended_function(
        &self,
        db: &SourceDb,
        declaration: &str,
        name: Symbol,
    ) -> Option<(Self, FunctionId, crate::LoweredBody)> {
        let module = self.module_of(self.main_crate());
        let file = self.modules[module].file;
        let source = self.files.get(&file)?;
        if source.expansion_of.is_some()
            || source.range_base != 0
            || self.def_map.scopes[module.index()]
                .values
                .contains_key(&name)
            || self.modules.iter().any(|(id, other)| {
                id != module
                    && other.block.is_none()
                    && self
                        .files
                        .get(&other.file)
                        .is_some_and(|f| f.path == source.path)
            })
        {
            return None;
        }
        let prefix = source.text();
        let parse = flux_syntax::parse_source_text_with_edition(
            format!("{prefix}\n{declaration}").into_boxed_str(),
            source.edition,
        );
        if !parse.errors().is_empty() {
            return None;
        }
        let mut db = db.with_reparsed_source(file, parse);
        let mut items = self.clone();
        let updated = db.shared(file);
        let function = ast::Fn::cast(updated.parse.root().children().last()?)?;
        if function.syntax().text_range().start() as usize <= prefix.len()
            || function.name()?.text() != name.as_str()
        {
            return None;
        }
        items.insert_file(file, Arc::clone(&updated));
        let from = items.counts();
        let mut collector = Collector::new(&mut db, &mut items);
        let ctx = Ctx { module, file };
        let _file = TypesFile::enter(file);
        let id = collector.collect_fn(ctx, function, None, None)?;
        collector.collect_anon_consts(ctx, function.syntax().id());
        crate::def_map::define_items(collector.items, from);
        collector.collect_legacy_consts();
        let mut expected = from;
        expected.functions += 1;
        if items.counts() != expected
            || !items.diagnostics.is_empty()
            || !items
                .lint_override_errors(module, file, function.syntax())
                .is_empty()
        {
            return None;
        }
        let body = crate::lower_function_body(function, &items, id);
        Some((items, id, body))
    }

    pub(crate) fn add_source_crate(
        &mut self,
        db: &mut SourceDb,
        root: FileId,
        name: Symbol,
        is_core: bool,
        dependencies: Vec<(Symbol, CrateId)>,
    ) {
        let from = self.counts();
        let scope_start = self.macro_scopes.len();
        let mut collector = Collector::new(db, self);
        collector.collect_crate(root, name, is_core, dependencies);
        collector.collect_pending_items(from);
        collector.collect_pending_body_macros(from);
        while !collector.pending_items.is_empty() {
            collector.collect_pending_items(from);
            collector.collect_pending_body_macros(from);
        }
        collector.expand_derives();
        collector.make_ctors();
        collector.make_test_harness(root);
        let macro_paths = std::mem::take(&mut collector.macro_paths);
        crate::def_map::resolve(collector.items, from);
        collector.collect_body_expansion_consts();
        collector.collect_legacy_consts();
        if collector.has_deferred_macro_scopes {
            collector.items.finish_macro_scopes(scope_start, from);
        }
        self.resolve_sized_dispatch(from);
        self.check_lint_overrides();
        // Early predecessor lookup must agree with completed scopes. A local
        // item/import declared later may shadow a dependency's import name.
        for call in macro_paths {
            if !matches!(self.resolve(call.module, &call.path, crate::def_map::Ns::Macros),
                Ok(crate::def_map::Resolved::Def(crate::def_map::Def::Macro(id))) if id == call.expected)
            {
                self.diagnostics.push(Diagnostic {
                    file: call.file,
                    range: call.range,
                    message: format!(
                        "cannot find macro `{}` in this scope",
                        self.macros[call.expected].name
                    ),
                });
            }
        }
    }
}

/// Reads crates' files and collects their items.
struct MacroPathCheck {
    module: ModuleId,
    path: Path,
    expected: MacroId,
    file: FileId,
    range: TextRange,
}

/// A macro import can refer to a module collected later. Keep its original
/// textual scope and associated owner while waiting for the item namespace.
enum PendingItemKind {
    Macro(Option<AssocOwner>),
    Procedural(Option<AssocOwner>),
    DeclarationMacros,
}

/// Which declarations an item macro is allowed to produce.
#[derive(Clone, Copy)]
enum AssocOwner {
    Impl(ImplId, bool),
    Trait(TraitId),
    Extern(Abi),
}
struct PendingItem {
    kind: PendingItemKind,
    ctx: Ctx,
    node: NodeId,
    scope: Option<MacroScopeId>,
    following_scope: Option<MacroScopeId>,
    depth: u32,
    diagnostic: Option<Diagnostic>,
}

/// An expression macro may import an export from a module collected later.
/// Keep its original textual environment rather than rewalking the body.
struct PendingBodyMacro {
    ctx: Ctx,
    node: NodeId,
    owner: Option<BodyOwner>,
    scope: Option<MacroScopeId>,
    depth: u32,
}

/// Direct calls are resolved after imports, before anonymous constants are checked.
struct LegacyCall {
    ctx: Ctx,
    node: NodeId,
    function: FunctionId,
    macro_scope: Option<MacroScopeId>,
}

#[derive(Clone, Copy)]
enum BodyOwner {
    Function(FunctionId),
    Const(ConstId),
}

impl BodyOwner {
    fn function(self) -> Option<FunctionId> {
        match self {
            Self::Function(function) => Some(function),
            Self::Const(_) => None,
        }
    }
}

/// A retained expansion whose anonymous constants are collected after those
/// written directly in its owning item.
struct BodyExpansionConsts {
    /// The expansion's file and the module of the block it is in.
    ctx: Ctx,
    /// The call, by the file it is in.
    call: (FileId, NodeId),
    owner: BodyOwner,
    macro_scope: Option<MacroScopeId>,
}

/// What a function's attributes say.
#[derive(Default)]
struct FnAttrs {
    inherits_overflow_checks: bool,
    const_unstable: bool,
    precise_live_drops: bool,
    intrinsic: bool,
    sized_dispatch: Option<super::sized_dispatch::Declaration>,
    legacy_const_generics: Box<[u32]>,
    track_caller: bool,
    inline: Option<super::InlineHint>,
    cold: bool,
    do_not_const_check: bool,
    lang: Option<Symbol>,
    link_name: Option<Symbol>,
    export_name: Option<(Symbol, TextRange)>,
    link_section: Option<Symbol>,
    naked: Option<TextRange>,
    panic_handler: Option<TextRange>,
    target_features: Option<Box<[Symbol]>>,
}

/// What the attributes of a struct, union or enum say.
struct AdtAttrs {
    derives: Vec<(Derive, TextRange)>,
    non_exhaustive: bool,
    lang: Option<Symbol>,
    hints: Vec<(Symbol, TextRange)>,
    repr_align: u32,
    repr_pack: Option<u32>,
}

struct Collector<'a> {
    legacy_calls: Vec<LegacyCall>,
    body_expansion_consts: Vec<BodyExpansionConsts>,
    pending_items: Vec<PendingItem>,
    pending_macro_imports: Vec<(Use, MacroScopeId)>,
    has_deferred_macro_scopes: bool,
    replaced_assoc_items: rustc_hash::FxHashSet<(FileId, NodeId)>,
    pending_body_macros: Vec<PendingBodyMacro>,
    /// Whether collecting declarations may have changed the body macro preview.
    namespace_preview_dirty: bool,
    collected_imports: rustc_hash::FxHashSet<(FileId, NodeId)>,
    macro_paths: Vec<MacroPathCheck>,
    db: &'a mut SourceDb,
    items: &'a mut ItemTree,
    /// The `#[derive]`s of a crate's structs, made into `impl` blocks
    /// after its other items, as rustc expands them.
    derives: Vec<(Ctx, StructId, Derive, TextRange, NodeId)>,
    /// The crate's structs and enums, whose tuple constructors become
    /// functions after its other items.
    ctors: Vec<(Ctx, StructId, NodeId)>,
    /// How many blocks with items each function has had, for their
    /// modules' names.
    block_counts: rustc_hash::FxHashMap<Option<FunctionId>, u32>,
    module_dir_kinds: rustc_hash::FxHashMap<ModuleId, ModuleDirKind>,
    /// The canonical paths of the files that modules with files are in.
    physical_paths: rustc_hash::FxHashMap<FileId, PathBuf>,
    /// The functions and `impl` blocks collected, by their nodes: what
    /// their anonymous constants are in.
    fn_ids: rustc_hash::FxHashMap<(FileId, NodeId), FunctionId>,
    impl_ids: rustc_hash::FxHashMap<(FileId, NodeId), ImplId>,
    adt_ids: rustc_hash::FxHashMap<(FileId, NodeId), StructId>,
    /// The `macro_rules!` macros in textual scope where collecting is.
    macro_scope: Option<MacroScopeId>,
    /// How many macro expansions the items being collected are in.
    expansion_depth: u32,
}

/// Whether `root` contains anything an anonymous constant is written in.
/// Most items do not, and need no walk for them.
fn may_have_anon_consts(root: SyntaxNode<'_>) -> bool {
    root.descendants().any(|n| {
        matches!(
            n.kind(),
            SyntaxKind::ARRAY_TYPE
                | SyntaxKind::ARRAY_EXPR
                | SyntaxKind::CONST_ARG
                | SyntaxKind::MACRO_TYPE
        )
    })
}

/// What the anonymous constants of an item see: the module, the `impl`
/// block (if `Self` may be used), the generic parameters (and whether
/// each is a const one), whether `Self` is generic, the function, and
/// the item's name, for rustc's names of them.
struct AnonScope {
    self_adt: Option<StructId>,
    module: ModuleId,
    owner: Option<Owner>,
    generics: Vec<(Symbol, bool)>,
    generic_self: bool,
    function: Option<FunctionId>,
    item: Symbol,
}

impl AnonScope {
    /// What to [`leave`](Self::leave) with: the scope without its generic
    /// parameters, and how many there are.
    fn enter(&self) -> (AnonScope, usize) {
        let scope = AnonScope {
            generics: Vec::new(),
            ..*self
        };
        (scope, self.generics.len())
    }

    fn leave(&mut self, (outer, params): (AnonScope, usize)) {
        let mut generics = std::mem::take(&mut self.generics);
        generics.truncate(params);
        *self = AnonScope { generics, ..outer };
    }
}

/// Where an anonymous constant is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AnonUse {
    /// An array type's length.
    Len,
    /// A repeat expression's count.
    Repeat,
    /// A const generic argument.
    Arg,
}

/// What collecting is inside of.
#[derive(Clone, Copy)]
struct Ctx {
    module: ModuleId,
    file: FileId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModuleDirKind {
    /// A default-loaded `foo.rs` has an implicit `foo/` for default children.
    FlatFile,
    /// File modules here need an explicit path until a module claims a directory.
    Block,
}

fn path_attribute_dir(dir: &FsPath, kind: Option<ModuleDirKind>) -> &FsPath {
    if kind == Some(ModuleDirKind::FlatFile) {
        dir.parent().unwrap_or_else(|| FsPath::new(""))
    } else {
        dir
    }
}

impl<'a> Collector<'a> {
    fn new(db: &'a mut SourceDb, items: &'a mut ItemTree) -> Self {
        Self {
            db,
            items,
            derives: Vec::new(),
            ctors: Vec::new(),
            block_counts: Default::default(),
            module_dir_kinds: Default::default(),
            physical_paths: Default::default(),
            fn_ids: Default::default(),
            impl_ids: Default::default(),
            adt_ids: Default::default(),
            macro_scope: None,
            expansion_depth: 0,
            macro_paths: Vec::new(),
            collected_imports: Default::default(),
            pending_items: Vec::new(),
            pending_macro_imports: Vec::new(),
            has_deferred_macro_scopes: false,
            replaced_assoc_items: Default::default(),
            pending_body_macros: Vec::new(),
            namespace_preview_dirty: true,
            legacy_calls: Vec::new(),
            body_expansion_consts: Vec::new(),
        }
    }

    /// Gives the diagnostics added since `start` without a file `file`.
    fn tag(&mut self, start: usize, file: FileId) {
        for d in &mut self.items.diagnostics[start..] {
            if d.file == FileId::UNKNOWN {
                d.file = file;
            }
        }
    }

    fn collect_crate(
        &mut self,
        root: FileId,
        name: Symbol,
        is_core: bool,
        dependencies: Vec<(Symbol, CrateId)>,
    ) {
        let krate = CrateId(self.items.crates.len() as u32);
        let dir = self
            .db
            .file(root)
            .path
            .parent()
            .map_or_else(PathBuf::new, FsPath::to_path_buf);
        let module = self.items.alloc_module(Module {
            name,
            parent: None,
            krate,
            file: root,
            dir,
            vis: Visibility::Public,
            def_range: TextRange::empty(0),
            block: None,
        });
        self.items.crates.push(CrateData {
            input_trace: crate::inputs::InputTrace::inheriting(self.db.inherited_env()),
            compilation_dir: self.db.crate_directory(root),
            package: self.db.crate_package(root),
            environment: self.db.crate_env(root),
            macro_use: Vec::new(),
            recursion_limit: RECURSION_LIMIT as usize,
            cfg: self.db.file(root).parse.tree().cfg_options().cloned(),
            edition: self.db.file(root).edition,
            name,
            root: module,
            is_core,
            externs: Vec::new(),
            extern_aliases: Vec::new(),
            loaded_externs: LoadedCrates::default(),
            dependencies,
            no_std: false,
            no_main: false,
        });
        if let Some(exports) = self.db.proc_macros(root) {
            self.items.insert_file(root, self.db.shared(root));
            self.items.crates[krate.0 as usize].no_std = true;
            for host in exports {
                let name = host.name;
                let id = self.items.macros.alloc(macros::MacroDef {
                    name,
                    kind: macros::MacroKind::ProcMacro(Arc::new(host.clone())),
                    krate,
                    file: root,
                    name_range: TextRange::empty(0),
                    group: 0,
                });
                self.items.exported_macros.insert((krate, name), id);
            }
        } else {
            self.collect_file(module, root);
        }
    }

    /// The items of a whole file, the contents of `module`.
    fn collect_file(&mut self, module: ModuleId, file: FileId) {
        let start = self.items.diagnostics.len();
        let shared = self.db.shared(file);
        self.items.insert_file(file, Arc::clone(&shared));
        let tree = shared.parse.tree();
        let source = ast::SourceFile::cast(tree.root()).expect("the root is a SOURCE_FILE");
        let is_core = self.items.is_core(module);
        if !item_enabled(source.syntax(), &mut self.items.diagnostics) {
            self.tag(start, file);
            return;
        }
        let crate_root = self.items.modules[module].parent.is_none();
        let attrs = crate::cfg::Attrs::new(source.attrs());
        if crate_root {
            if let Some(limit) = attrs.iter().find_map(|attr| {
                (attr_name(attr) == Some("recursion_limit"))
                    .then(|| super::attributes::integer_limit_attr(attr))
                    .flatten()
            }) {
                let own = self.items.modules[module].krate;
                self.items.crates[own.0 as usize].recursion_limit = limit;
            }
            let expected = self.items.crates[self.items.modules[module].krate.0 as usize].name;
            for attr in attrs.iter().filter(|a| attr_name(*a) == Some("crate_name")) {
                if let Some(ast::Expr::Literal(literal)) = attr.meta().and_then(|m| m.expr())
                    && let Some(token) = literal.value().filter(|t| t.kind() == SyntaxKind::STRING)
                    && let Ok(name) = crate::literal::unescape_str(token.text())
                    && name != expected.as_str()
                {
                    self.items.diagnostics.push(Diagnostic::new(
                        attr.syntax().text_range(),
                        "crate name does not match the supplied crate name",
                    ));
                }
            }
        }
        let no_std = crate_root && attrs.iter().any(|a| attr_name(a) == Some("no_std"));
        if crate_root {
            let own = self.items.modules[module].krate;
            let data = &mut self.items.crates[own.0 as usize];
            data.no_std |= no_std;
            data.no_main = attrs.iter().any(|a| attr_name(a) == Some("no_main"));
        }
        check_inner_attrs(
            source.attrs(),
            is_core,
            crate_root,
            self.db.crate_output_overridden(file),
            self.db.file(self.items.real_file(file)),
            &self.items.crates[self.items.modules[module].krate.0 as usize],
            &mut self.items.diagnostics,
        );
        let items: Vec<NodeId> = source.items().map(|i| i.syntax().id()).collect();
        self.collect_items(Ctx { module, file }, &items);
        self.tag(start, file);
    }

    /// Items by node, so that collecting them can read more files.
    fn collect_items(&mut self, ctx: Ctx, items: &[NodeId]) {
        let _file = TypesFile::enter(ctx.file);
        self.precollect_imports(ctx, items.iter().copied());
        for &node in items {
            let shared = self.db.shared(ctx.file);
            self.collect_scoped_item(ctx, shared.parse.tree().node(node));
        }
    }

    fn collect_scoped_item(&mut self, ctx: Ctx, syntax: SyntaxNode<'_>) {
        fn has_declaration_macro(node: SyntaxNode<'_>) -> bool {
            match node.kind() {
                SyntaxKind::MODULE | SyntaxKind::BLOCK_EXPR => false,
                SyntaxKind::MACRO_TYPE => true,
                SyntaxKind::ATTR => ast::Attr::cast(node).is_some_and(|attr| {
                    matches!(
                        attr_name(attr),
                        Some("deprecated" | "export_name" | "link_name")
                    ) && node
                        .descendants()
                        .any(|child| child.kind() == SyntaxKind::MACRO_EXPR)
                }),
                _ => node.children().any(has_declaration_macro),
            }
        }
        let start = self.items.diagnostics.len();
        if self.scoped_item_enabled(ctx, syntax, None) {
            self.namespace_preview_dirty = true;
            let kind = if self.items.has_pending_macro_scope(self.macro_scope)
                && has_declaration_macro(syntax)
            {
                Some(PendingItemKind::DeclarationMacros)
            } else if self.proc_item_needs_scope(ctx, syntax) {
                Some(PendingItemKind::Procedural(None))
            } else {
                None
            };
            if let Some(kind) = kind {
                self.pending_items.push(PendingItem {
                    kind,
                    ctx,
                    node: syntax.id(),
                    scope: self.macro_scope,
                    following_scope: None,
                    depth: self.expansion_depth,
                    diagnostic: None,
                });
            } else {
                self.collect_proc_or_regular_item(ctx, syntax.id());
            }
        }
        self.tag(start, ctx.file);
    }

    fn collect_proc_or_regular_item(&mut self, ctx: Ctx, node: NodeId) {
        if !self.collect_proc_item(ctx, node, None) {
            self.collect_item_expanding_types(ctx, node);
            self.collect_anon_consts(ctx, node);
        }
    }

    /// External imports have item scope, so an invocation can precede its
    /// alias. Imports of current textual macros still follow their definitions.
    fn precollect_imports(&mut self, ctx: Ctx, nodes: impl Iterator<Item = NodeId>) {
        let shared = self.db.shared(ctx.file);
        for node in nodes {
            let syntax = shared.parse.tree().node(node);
            fn external_tree(
                items: &ItemTree,
                module: ModuleId,
                tree: ast::UseTree<'_>,
                prefix: bool,
            ) -> bool {
                let external = prefix
                    || tree
                        .path()
                        .and_then(|path| lower_path(path, &mut Vec::new()))
                        .is_some_and(|path| {
                            matches!(path.anchor, PathAnchor::Plain | PathAnchor::Global)
                                && (path.segments.len() > 1 || tree.use_tree_list().is_some())
                                && path
                                    .segments
                                    .first()
                                    .is_some_and(|&name| items.extern_crate(name, module).is_some())
                        });
                if let Some(list) = tree.use_tree_list() {
                    list.use_trees()
                        .all(|tree| external_tree(items, module, tree, external))
                } else {
                    external
                }
            }
            let external = syntax.kind() == SyntaxKind::EXTERN_CRATE
                || ast::Use::cast(syntax)
                    .and_then(|u| u.use_tree())
                    .is_some_and(|tree| external_tree(self.items, ctx.module, tree, false));
            // An attribute macro may remove or replace this import. Do not
            // expose it before expansion; unresolved custom attributes must
            // also wait until all ordinary imports have been collected.
            let attrs = crate::cfg::Attrs::new(syntax.children().filter_map(ast::Attr::cast));
            let may_replace = self.db.has_proc_macros()
                && attrs.iter().any(|attr| {
                    let mut errors = Vec::new();
                    check_attr(attr, &mut errors);
                    if !errors.is_empty() {
                        return true;
                    }
                    let Some(path) = attr.meta().and_then(|m| m.path()) else {
                        return false;
                    };
                    let mut tokens = Vec::new();
                    macros::tt::tokens_of(path.syntax(), &mut tokens);
                    self.proc_path(ctx, &tokens).is_some()
                });
            if external && !may_replace && item_enabled(syntax, &mut Vec::new()) {
                let start = self.items.diagnostics.len();
                self.collect_item(ctx, node);
                self.tag(start, ctx.file);
            }
        }
    }

    /// [`Collector::collect_item`], with the macro calls in its declaration
    /// expanded first. Bodies and inline modules handle their own scopes.
    fn collect_item_expanding_types(&mut self, ctx: Ctx, node: NodeId) {
        let shared = self.db.shared(ctx.file);
        let syntax = shared.parse.tree().node(node);
        if !syntax
            .descendants()
            .any(|d| d.kind() == SyntaxKind::MACRO_TYPE)
        {
            self.collect_item(ctx, node);
            return;
        }
        with_macro_types(|| {
            let mut diagnostics = Vec::new();
            expand_types(
                syntax,
                Some(ctx.file),
                &mut diagnostics,
                &mut |call, file, diagnostics| {
                    self.expand_type_call(
                        Ctx {
                            file: file.unwrap_or(ctx.file),
                            ..ctx
                        },
                        call,
                        diagnostics,
                        false,
                    )
                },
            );
            self.items.diagnostics.extend(diagnostics);
            self.collect_item(ctx, node);
        });
    }

    fn collect_item(&mut self, ctx: Ctx, node: NodeId) {
        self.namespace_preview_dirty = true;
        let shared = self.db.shared(ctx.file);
        let tree = shared.parse.tree();
        let item = ast::Item::cast(tree.node(node)).expect("items are ITEM nodes");
        match item {
            ast::Item::Fn(f) => {
                self.collect_fn(ctx, f, None, None);
            }
            ast::Item::Impl(imp) => {
                self.collect_impl(ctx, imp);
            }
            ast::Item::ExternBlock(block) => {
                self.collect_extern_block(ctx, block);
            }
            ast::Item::Union(u) => self.collect_union(ctx, u),
            ast::Item::Struct(s) => {
                self.collect_struct(ctx, s);
            }
            ast::Item::Module(m) => {
                self.collect_module(ctx, m);
            }
            ast::Item::Use(u) => {
                if self.collected_imports.insert((ctx.file, node)) {
                    self.collect_use(ctx, u);
                }
            }
            ast::Item::Const(c) => {
                self.collect_const(ctx, c, None);
            }
            ast::Item::Enum(e) => {
                self.collect_enum(ctx, e);
            }
            ast::Item::ExternCrate(e) => {
                if self.collected_imports.insert((ctx.file, node)) {
                    self.collect_extern_crate(ctx, e);
                }
            }
            ast::Item::MacroCall(mc) => {
                self.collect_macro_call(ctx, mc);
            }
            ast::Item::Static(st) => {
                self.collect_static(ctx, st, false);
            }
            ast::Item::Trait(t) => {
                self.collect_trait(ctx, t);
            }
            ast::Item::TypeAlias(t) => {
                self.collect_type_alias(ctx, t);
            }
        }
    }

    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.items.diagnostics.push(Diagnostic::new(range, message));
    }

    fn check_item_attr(&mut self, ctx: Ctx, attr: ast::Attr<'_>) {
        if attr_name(attr) == Some("deprecated") {
            let mut diagnostics = Vec::new();
            let site = self.macro_call_site(ctx);
            super::attributes::deprecated_attr(attr, Some(&site), &mut diagnostics);
            self.items.diagnostics.extend(diagnostics);
        } else {
            check_attr(attr, &mut self.items.diagnostics);
        }
    }

    /// `type Pair<T> = (T, T);`, outside traits and `impl` blocks.
    fn collect_type_alias(&mut self, ctx: Ctx, t: ast::TypeAlias<'_>) {
        let mut diagnostics = Vec::new();
        let site = self.macro_call_site(ctx);
        super::attributes::check_attrs_with(t.attrs(), &mut diagnostics, |attr, diagnostics| {
            if attr_name(attr) == Some("deprecated") {
                super::attributes::deprecated_attr(attr, Some(&site), diagnostics);
            } else {
                check_attr(attr, diagnostics);
            }
        });
        self.items.diagnostics.extend(diagnostics);
        let vis = self.visibility(ctx, t.visibility());
        let Some(name) = t.name() else {
            return;
        };
        let diagnostics = &mut self.items.diagnostics;
        let item_range = TextRange::new(def_start(t.syntax()), t.syntax().text_range().end());
        if let Some(list) = t.type_bound_list() {
            diagnostics.push(Diagnostic::new(
                list.syntax().text_range(),
                "bounds on `type`s in this context have no effect",
            ));
        }
        let equals = t.eq_token().map(|token| token.raw_range().start());
        let after_type = |clause: &ast::WhereClause<'_>| {
            equals.is_some_and(|equals| clause.syntax().raw_range().start() > equals)
        };
        // Bounds on its parameters are not enforced, as in rustc: they
        // are kept only to resolve their traits.
        let generics = collect_generics(
            t.generic_param_list(),
            t.where_clauses().find(|clause| !after_type(clause)),
            Defaults::Alias,
            diagnostics,
        );
        for clause in t.where_clauses().filter(after_type) {
            diagnostics.push(Diagnostic::new(
                clause.syntax().text_range(),
                "where clauses are not allowed after the type for type aliases",
            ));
        }
        let (ty, ty_range) = match t.ty() {
            Some(ty) => {
                let mut lowered = lower_type(Some(ty), diagnostics);
                let site = ImplTraitSite::Unstable("type aliases");
                reject_impl_trait(&mut lowered, site, diagnostics);
                (lowered, ty.syntax().text_range())
            }
            None => {
                diagnostics.push(Diagnostic::new(item_range, "free type alias without body"));
                (TypeRef::Error, item_range)
            }
        };
        let name_range = name.syntax().text_range();
        self.items.type_aliases.alloc(TypeAlias {
            name: Symbol::intern(name.text()),
            generics,
            ty,
            ty_range,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            name_range,
            def_range: TextRange::new(def_start(t.syntax()), name_range.end()),
        });
    }

    /// `type Out: Bound;` in trait `id`.
    fn collect_trait_type(&mut self, id: TraitId, t: ast::TypeAlias<'_>) {
        let diagnostics = &mut self.items.diagnostics;
        check_attrs(t.attrs(), diagnostics);
        let Some(name) = t.name() else {
            return;
        };
        let item_range = TextRange::new(def_start(t.syntax()), t.syntax().text_range().end());
        if let Some(vis) = t.visibility() {
            diagnostics.push(Diagnostic::new(
                vis.syntax().text_range(),
                "visibility qualifiers are not permitted here",
            ));
        }
        let generics = associated_generics(t, diagnostics);
        if t.ty().is_some() {
            diagnostics.push(Diagnostic::new(
                item_range,
                "associated type defaults are unstable",
            ));
        }
        let mut bounds = Vec::new();
        let mut relaxed = Vec::new();
        let mut lifetime_bounds = Vec::new();
        if let Some(list) = t.type_bound_list() {
            lower_bounds(
                list,
                &mut bounds,
                Some(&mut lifetime_bounds),
                Relaxed::Collect(&mut relaxed),
                diagnostics,
            );
        }
        if relaxed.len() > 1 {
            diagnostics.push(Diagnostic::new(
                relaxed[1],
                "duplicate relaxed `Sized` bounds",
            ));
        }
        let maybe_unsized = !relaxed.is_empty();
        for bound in &mut bounds {
            reject_impl_trait_in_path(&mut bound.path, IN_BOUNDS, diagnostics);
        }
        let name_range = name.syntax().text_range();
        let name = Symbol::intern(name.text());
        let data = &mut self.items.traits[id];
        if data.types.iter().any(|ty| ty.name == name) {
            diagnostics.push(Diagnostic::new(
                item_range,
                format!("the name `{name}` is defined multiple times"),
            ));
            return;
        }
        if generics.is_empty()
            && generics.lifetimes.is_empty()
            && generics.predicates.is_empty()
            && generics.outlives.is_empty()
            && generics.type_outlives.is_empty()
        {
            let mut predicates = Vec::new();
            let mut outlives = Vec::new();
            for bound in &mut bounds {
                if bound
                    .path
                    .args
                    .last()
                    .is_none_or(|args| args.as_ref().is_none_or(|args| args.bounds.is_empty()))
                {
                    continue;
                }
                // In `type Item: TryFrom<Source, Error: Into<E>>`, the
                // nested subject is `<Self::Item as TryFrom<Source>>::Error`.
                let mut subject = Path::single(name);
                subject.qself = Some(Box::new(super::QSelf {
                    associated_bound: true,
                    ty: TypeRef::Path(Path::single(kw::SelfUpper)),
                    ty_range: name_range,
                    trait_: None,
                    range: name_range,
                }));
                let mut expanded = vec![WherePredicate {
                    ty: TypeRef::Path(subject),
                    ty_range: name_range,
                    bound: bound.clone(),
                }];
                super::generics::expand_associated_bounds(
                    &mut expanded,
                    &mut outlives,
                    diagnostics,
                );
                let mut expanded = expanded.into_iter();
                *bound = expanded.next().expect("the root bound is retained").bound;
                predicates.extend(expanded);
            }
            if !predicates.is_empty() {
                let mut written = std::mem::take(&mut data.generics.predicates).into_vec();
                written.extend(predicates);
                data.generics.predicates = written.into_boxed_slice();
            }
            if !outlives.is_empty() {
                let mut written = std::mem::take(&mut data.generics.type_outlives).into_vec();
                written.extend(outlives);
                data.generics.type_outlives = written.into_boxed_slice();
            }
        }
        data.types.push(TraitType {
            maybe_unsized,
            name,
            generics,
            bounds: bounds.into(),
            lifetime_bounds: lifetime_bounds.into(),
            name_range,
            item_range,
        });
    }

    /// `type Out = T;` in `impl` block `id`.
    fn collect_impl_type(&mut self, id: ImplId, t: ast::TypeAlias<'_>, is_trait_impl: bool) {
        let diagnostics = &mut self.items.diagnostics;
        check_attrs(t.attrs(), diagnostics);
        let item_range = TextRange::new(def_start(t.syntax()), t.syntax().text_range().end());
        let Some(name) = t.name() else {
            return;
        };
        if !is_trait_impl {
            diagnostics.push(Diagnostic::new(
                item_range,
                "inherent associated types are unstable",
            ));
            return;
        }
        if let Some(vis) = t.visibility() {
            diagnostics.push(Diagnostic::new(
                vis.syntax().text_range(),
                "visibility qualifiers are not permitted here",
            ));
        }
        let generics = associated_generics(t, diagnostics);
        if let Some(list) = t.type_bound_list() {
            diagnostics.push(Diagnostic::new(
                list.syntax().text_range(),
                "bounds on `type`s in `impl`s have no effect",
            ));
        }
        let (ty, ty_range) = match t.ty() {
            Some(ty) => {
                let range = ty.syntax().text_range();
                let mut lowered = lower_type(Some(ty), diagnostics);
                let site = ImplTraitSite::Unstable("associated types");
                reject_impl_trait(&mut lowered, site, diagnostics);
                (lowered, range)
            }
            None => {
                // Reported; defined too.
                diagnostics.push(Diagnostic::new(
                    item_range,
                    "associated type in `impl` without body",
                ));
                (TypeRef::Error, item_range)
            }
        };
        let name_range = name.syntax().text_range();
        let name = Symbol::intern(name.text());
        let imp = &mut self.items.impls[id];
        if imp.types.iter().any(|t| t.name == name) {
            diagnostics.push(Diagnostic::new(
                item_range,
                format!("duplicate definitions with name `{name}`:"),
            ));
            return;
        }
        imp.types.push(ImplType {
            name,
            generics,
            ty,
            ty_range,
            name_range,
            item_range,
        });
    }

    fn collect_trait(&mut self, ctx: Ctx, t: ast::Trait<'_>) {
        let is_core = self.items.is_core(ctx.module);
        let mut lang = None;
        let mut on_unimplemented = None;
        let attrs = crate::cfg::Attrs::new(t.attrs());
        for attr in attrs.iter() {
            if let Some(message) = on_unimplemented_attr(attr) {
                on_unimplemented = message;
                continue;
            }
            match lang_attr(attr) {
                Some(name) if is_core => lang = Some(name),
                _ => self.check_item_attr(ctx, attr),
            }
        }
        let vis = self.visibility(ctx, t.visibility());
        let Some(name) = t.name() else {
            return;
        };
        let diagnostics = &mut self.items.diagnostics;
        let mut generics = collect_generics(
            t.generic_param_list(),
            t.where_clause(),
            Defaults::Trait,
            diagnostics,
        );
        let mut supertraits = Vec::new();
        let mut lifetimes = Vec::new();
        if let Some(list) = t.type_bound_list() {
            lower_bounds(
                list,
                &mut supertraits,
                Some(&mut lifetimes),
                Relaxed::Supertrait,
                diagnostics,
            );
        }
        let mut type_outlives = generics.type_outlives.into_vec();
        let mut predicates = generics.predicates.into_vec();
        type_outlives.extend(lifetimes.into_iter().map(|lifetime| TypeOutlives {
            ty: TypeRef::Path(Path::single(kw::SelfUpper)),
            ty_range: name.syntax().text_range(),
            lifetime,
        }));
        for bound in &mut supertraits {
            reject_impl_trait_in_path(&mut bound.path, IN_BOUNDS, diagnostics);
            if bound
                .path
                .args
                .last()
                .and_then(Option::as_ref)
                .is_some_and(|args| !args.bounds.is_empty())
            {
                let mut expanded = vec![WherePredicate {
                    ty: TypeRef::Path(Path::single(kw::SelfUpper)),
                    ty_range: bound.range,
                    bound: bound.clone(),
                }];
                super::generics::expand_associated_bounds(
                    &mut expanded,
                    &mut type_outlives,
                    diagnostics,
                );
                let mut expanded = expanded.into_iter();
                *bound = expanded
                    .next()
                    .expect("the root bound is always retained")
                    .bound;
                predicates.extend(expanded);
            }
        }
        generics.predicates = predicates.into();
        generics.type_outlives = type_outlives.into();
        let name_range = name.syntax().text_range();
        let id = self.items.traits.alloc(Trait {
            name: Symbol::intern(name.text()),
            generics,
            supertraits: supertraits.into(),
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            is_unsafe: t.unsafe_token().is_some(),
            lang,
            on_unimplemented,
            functions: Vec::new(),
            consts: Vec::new(),
            types: Vec::new(),
            name_range,
            def_range: TextRange::new(def_start(t.syntax()), name_range.end()),
        });
        if let Some(lang) = lang {
            self.items.lang_traits.insert(lang, id);
        }
        let Some(list) = t.assoc_item_list() else {
            return;
        };
        check_attrs(list.attrs(), &mut self.items.diagnostics);
        let nodes: Vec<_> = list.items().map(|item| item.syntax().id()).collect();
        self.collect_assoc_items(ctx, AssocOwner::Trait(id), &nodes);
    }

    fn collect_trait_item(&mut self, ctx: Ctx, id: TraitId, item: ast::Item<'_>) {
        let what = match item {
            ast::Item::Fn(f) => {
                if let Some(function) = self.collect_fn(ctx, f, None, Some(Owner::Trait(id))) {
                    let data = &self.items.functions[function];
                    let duplicate = self.items.traits[id].value(self.items, data.name).is_some();
                    if duplicate {
                        // rustc's span has a bodiless item's `;`.
                        let range = if data.has_body {
                            data.def_range
                        } else {
                            data.item_range
                        };
                        let name = data.name;
                        self.items.diagnostics.push(Diagnostic::new(
                            range,
                            format!("the name `{name}` is defined multiple times"),
                        ));
                    } else {
                        self.items.traits[id].functions.push(function);
                        let name = self.items.functions[function].name;
                        self.items.trait_fns.entry(name).or_default().push(id);
                    }
                }
                return;
            }
            ast::Item::Const(c) => {
                let Some(konst) = self.collect_const(ctx, c, Some(Owner::Trait(id))) else {
                    return;
                };
                let data = &self.items.consts[konst];
                let Some(name) = data.name else {
                    return;
                };
                if self.items.traits[id].value(self.items, name).is_some() {
                    self.items.diagnostics.push(Diagnostic::new(
                        data.item_range,
                        format!("the name `{name}` is defined multiple times"),
                    ));
                } else {
                    self.items.traits[id].consts.push(konst);
                    self.items.trait_fns.entry(name).or_default().push(id);
                }
                return;
            }
            ast::Item::TypeAlias(t) => {
                self.collect_trait_type(id, t);
                return;
            }
            ast::Item::MacroCall(call) => {
                self.collect_assoc_macro(ctx, AssocOwner::Trait(id), call);
                return;
            }
            _ => "items like this in traits",
        };
        unsupported(
            &mut self.items.diagnostics,
            item.syntax().text_range(),
            what,
        );
    }

    fn collect_impl(&mut self, ctx: Ctx, imp: ast::Impl<'_>) {
        if let Some(token) = imp.default_token() {
            self.items.diagnostics.push(Diagnostic::new(
                token.text_range(),
                "specialization is not supported yet",
            ));
        }
        let root = self.items.crates[self.items.modules[ctx.module].krate.0 as usize].root;
        let file = self.items.modules[root].file;
        let trusted_drop =
            [FileId::CORE_ROOT, FileId::alloc_root(), FileId::std_root()].contains(&file);
        let diagnostics = &mut self.items.diagnostics;
        check_attrs(imp.attrs(), diagnostics);
        if let Some(bang) = imp.bang_token() {
            diagnostics.push(Diagnostic::new(
                bang.text_range(),
                "negative impls are not supported yet",
            ));
            return;
        }
        let range = imp.syntax().text_range();
        if let Some(vis) = imp.visibility() {
            diagnostics.push(Diagnostic::new(
                vis.syntax().text_range(),
                "visibility qualifiers are not permitted here",
            ));
        }
        let generics = collect_impl_generics(
            imp.generic_param_list(),
            imp.where_clause(),
            trusted_drop,
            diagnostics,
        );
        if (generics.params.iter().any(|p| p.may_dangle)
            || generics.lifetimes.iter().any(|p| p.may_dangle))
            && (imp.unsafe_token().is_none() || imp.trait_ty().is_none())
        {
            diagnostics.push(Diagnostic::new(
                range,
                "`may_dangle` requires an unsafe `Drop` impl",
            ));
        }
        let trait_ref = match imp.trait_ty() {
            Some(ty) => match lower_bound_type(ty, diagnostics) {
                Some(mut bound) => {
                    let site = ImplTraitSite::NotAllowed("traits");
                    reject_impl_trait_in_path(&mut bound.path, site, diagnostics);
                    Some(bound)
                }
                None => return,
            },
            // `impl for S`, reported by the parser.
            None if imp.for_token().is_some() => return,
            None => None,
        };
        if trait_ref.is_none()
            && let Some(token) = imp.unsafe_token()
        {
            diagnostics.push(Diagnostic::new(
                token.text_range(),
                "inherent impls cannot be unsafe",
            ));
        }
        let mut self_ty = lower_type(imp.self_ty(), diagnostics);
        reject_impl_trait(
            &mut self_ty,
            ImplTraitSite::NotAllowed("impl headers"),
            diagnostics,
        );
        let self_range = imp.self_ty().map_or(range, |t| t.syntax().text_range());
        let header_end = imp
            .where_clause()
            .map_or(self_range.end(), |w| w.syntax().text_range().end());
        let def_range = TextRange::new(def_start(imp.syntax()), header_end);
        let is_trait_impl = trait_ref.is_some();
        let id = self.items.impls.alloc(Impl {
            generics,
            trait_ref,
            trait_: None,
            is_unsafe: imp.unsafe_token().is_some(),
            self_ty,
            self_range,
            def_range,
            module: ctx.module,
            file: ctx.file,
            target: None,
            functions: Vec::new(),
            consts: Vec::new(),
            types: Vec::new(),
        });
        self.impl_ids.insert((ctx.file, imp.syntax().id()), id);
        let Some(list) = imp.assoc_item_list() else {
            return;
        };
        check_attrs(list.attrs(), &mut self.items.diagnostics);
        let nodes: Vec<_> = list.items().map(|item| item.syntax().id()).collect();
        self.collect_assoc_items(ctx, AssocOwner::Impl(id, is_trait_impl), &nodes);
    }

    fn collect_assoc_items(&mut self, ctx: Ctx, owner: AssocOwner, nodes: &[NodeId]) {
        let _file = TypesFile::enter(ctx.file);
        let shared = self.db.shared(ctx.file);
        for &node in nodes {
            let syntax = shared.parse.tree().node(node);
            let test = match owner {
                AssocOwner::Trait(_) | AssocOwner::Extern(_) => None,
                AssocOwner::Impl(..) => Some(false),
            };
            if !self.scoped_item_enabled(ctx, syntax, test) {
                continue;
            }
            if self.proc_item_needs_scope(ctx, syntax) {
                self.replaced_assoc_items.insert((ctx.file, node));
                self.pending_items.push(PendingItem {
                    kind: PendingItemKind::Procedural(Some(owner)),
                    ctx,
                    node,
                    scope: self.macro_scope,
                    following_scope: None,
                    depth: self.expansion_depth,
                    diagnostic: None,
                });
            } else if self.collect_proc_item(ctx, node, Some(owner)) {
                self.replaced_assoc_items.insert((ctx.file, node));
            } else {
                self.collect_assoc_item(ctx, owner, syntax);
            }
        }
    }

    fn collect_pending_procedural_item(
        &mut self,
        ctx: Ctx,
        syntax: SyntaxNode<'_>,
        owner: Option<AssocOwner>,
    ) {
        let Some(owner) = owner else {
            self.collect_proc_or_regular_item(ctx, syntax.id());
            return;
        };
        if !self.collect_proc_item(ctx, syntax.id(), Some(owner)) {
            self.replaced_assoc_items.remove(&(ctx.file, syntax.id()));
            self.collect_assoc_item(ctx, owner, syntax);
            self.collect_assoc_anon_consts(ctx, owner, &[syntax.id()]);
        }
    }

    fn collect_assoc_item(&mut self, ctx: Ctx, owner: AssocOwner, syntax: SyntaxNode<'_>) {
        let Some(item) = ast::Item::cast(syntax) else {
            return;
        };
        match owner {
            AssocOwner::Impl(id, is_trait_impl) => {
                self.collect_impl_item(ctx, id, is_trait_impl, item)
            }
            AssocOwner::Trait(id) => self.collect_trait_item(ctx, id, item),
            AssocOwner::Extern(abi) => self.collect_extern_item(ctx, abi, item),
        }
    }

    fn collect_impl_item(
        &mut self,
        ctx: Ctx,
        id: ImplId,
        is_trait_impl: bool,
        item: ast::Item<'_>,
    ) {
        let what = match item {
            ast::Item::Fn(f) => {
                if let Some(function) = self.collect_fn(ctx, f, None, Some(Owner::Impl(id))) {
                    let (name, range) = {
                        let data = &self.items.functions[function];
                        (data.name, data.item_range)
                    };
                    if !(is_trait_impl && self.duplicate_value(id, name, range)) {
                        self.items.impls[id].functions.push(function);
                    }
                }
                return;
            }
            ast::Item::Const(c) => {
                if let Some(konst) = self.collect_const(ctx, c, Some(Owner::Impl(id))) {
                    let (name, range) = {
                        let data = &self.items.consts[konst];
                        (data.name, data.item_range)
                    };
                    let duplicate = name
                        .is_some_and(|name| is_trait_impl && self.duplicate_value(id, name, range));
                    if !duplicate {
                        self.items.impls[id].consts.push(konst);
                    }
                }
                return;
            }
            ast::Item::TypeAlias(t) => {
                self.collect_impl_type(id, t, is_trait_impl);
                return;
            }
            ast::Item::MacroCall(call) => {
                self.collect_assoc_macro(ctx, AssocOwner::Impl(id, is_trait_impl), call);
                return;
            }
            _ => "items like this in `impl` blocks",
        };
        unsupported(
            &mut self.items.diagnostics,
            item.syntax().text_range(),
            what,
        );
    }

    /// Associated items from a macro keep the surrounding impl or trait
    /// owner. They must not enter the module namespace as ordinary item
    /// macros do.
    fn collect_assoc_macro(&mut self, ctx: Ctx, owner: AssocOwner, call: ast::MacroCall<'_>) {
        check_attrs(call.attrs(), &mut self.items.diagnostics);
        let (owner_name, position) = match owner {
            AssocOwner::Impl(..) => ("impls", "non-impl item macro in impl item position"),
            AssocOwner::Trait(_) => ("traits", "non-trait item macro in trait item position"),
            AssocOwner::Extern(_) => (
                "extern blocks",
                "non-extern item macro in extern item position",
            ),
        };
        if macros::is_macro_rules(call.syntax()) {
            self.items.diagnostics.push(Diagnostic::new(
                call.syntax().text_range(),
                format!("macro definitions are not supported in {owner_name}"),
            ));
            return;
        }
        let Some(path) = call.path() else { return };
        let def = match macros::resolve::<()>(self.items, path, &[], self.macro_scope, ctx.module) {
            Ok(macros::Resolved::Def(id)) => id,
            Ok(macros::Resolved::Local(_)) => unreachable!(),
            Err(error) => {
                self.pending_items.push(PendingItem {
                    kind: PendingItemKind::Macro(Some(owner)),
                    ctx,
                    node: call.syntax().id(),
                    scope: self.macro_scope,
                    following_scope: None,
                    depth: self.expansion_depth,
                    diagnostic: Some(error),
                });
                return;
            }
        };
        self.record_macro_path(ctx, path, def);
        let def = self.items.macros[def].clone();
        if matches!(
            def.kind,
            macros::MacroKind::Builtin(macros::Builtin::Include)
        ) && !matches!(owner, AssocOwner::Extern(_))
        {
            self.items.diagnostics.push(Diagnostic::new(
                call.syntax().text_range(),
                format!("{position}: include"),
            ));
            return;
        }
        if (self.items).expansion_too_deep(ctx.module, self.expansion_depth) {
            self.items.diagnostics.push(Diagnostic::new(
                call.syntax().text_range(),
                format!("recursion limit reached while expanding `{}!`", def.name),
            ));
            return;
        }
        let site = self.macro_call_site(ctx);
        let mut diagnostics = Vec::new();
        let expansion = macros::expand(
            &def,
            call.syntax(),
            &site,
            flux_syntax::parser::Fragment::Items,
            &mut diagnostics,
        );
        self.items.diagnostics.extend(diagnostics);
        let Some(expansion) = expansion else { return };
        let Some(file) = self.add_macro_source(
            ctx.file,
            call.syntax().text_range(),
            expansion.parse,
            expansion.included_path,
        ) else {
            return;
        };
        self.collect_assoc_expansion(ctx, owner, file);
    }

    fn collect_assoc_expansion(&mut self, ctx: Ctx, owner: AssocOwner, file: FileId) {
        let shared = self.db.shared(file);
        self.items.insert_file(file, Arc::clone(&shared));
        let nodes: Vec<_> = shared
            .parse
            .tree()
            .root()
            .children()
            .filter(|node| is_item_kind(node.kind()))
            .map(|node| node.id())
            .collect();
        self.expansion_depth += 1;
        let start = self.items.diagnostics.len();
        with_macro_types(|| {
            let ctx = Ctx { file, ..ctx };
            let mut diagnostics = Vec::new();
            expand_types(
                shared.parse.tree().root(),
                Some(ctx.file),
                &mut diagnostics,
                &mut |call, file, diagnostics| {
                    self.expand_type_call(
                        Ctx {
                            file: file.unwrap_or(ctx.file),
                            ..ctx
                        },
                        call,
                        diagnostics,
                        true,
                    )
                },
            );
            self.items.diagnostics.extend(diagnostics);
            self.collect_assoc_items(ctx, owner, &nodes);
            self.collect_assoc_anon_consts(ctx, owner, &nodes);
        });
        self.tag(start, file);
        self.expansion_depth -= 1;
    }

    /// Whether trait `impl` block `id` already has a function or constant
    /// called `name`, reported at `range` (E0201): they share a namespace.
    fn duplicate_value(&mut self, id: ImplId, name: Symbol, range: TextRange) -> bool {
        let imp = &self.items.impls[id];
        let items = &self.items;
        let exists = imp
            .functions
            .iter()
            .any(|&f| items.functions[f].name == name)
            || imp
                .consts
                .iter()
                .any(|&c| items.consts[c].name == Some(name));
        if exists {
            self.items.diagnostics.push(Diagnostic::new(
                range,
                format!("duplicate definitions with name `{name}`:"),
            ));
        }
        exists
    }

    /// Reads the attributes of `f`, and reports those it cannot have.
    fn fn_attrs(
        &mut self,
        ctx: Ctx,
        f: ast::Fn<'_>,
        in_extern_block: bool,
        owner: Option<Owner>,
    ) -> FnAttrs {
        let is_core = self.items.is_core(ctx.module);
        let is_builtin = is_core || self.items.is_std(ctx.module);
        let module = &self.items.modules[ctx.module];
        let native_macro_entry = !in_extern_block
            && owner.is_none()
            && module.parent.is_none()
            && self.db.is_native_macro_host(module.file);
        let mut out = FnAttrs::default();
        let attrs = crate::cfg::Attrs::new(f.attrs());
        let has_target_feature = attrs.iter().any(|a| attr_name(a) == Some("target_feature"));
        let mut enabled_features = Vec::new();
        if has_target_feature
            && f.unsafe_token().is_none()
            && owner.is_some_and(|owner| match owner {
                Owner::Trait(_) => true,
                Owner::Impl(id) => self.items.impls[id].trait_ref.is_some(),
            })
        {
            self.error(
                f.syntax().text_range(),
                "`target_feature` cannot be applied to safe trait methods",
            );
        }
        for attr in attrs.iter() {
            let name = attr_name(attr);
            let range = attr.syntax().text_range();
            let is_unsafe = attr.meta().is_some_and(|m| m.unsafe_token().is_some());
            let has_input = attr
                .meta()
                .is_some_and(|m| m.token_tree().is_some() || m.eq_token().is_some());
            if native_macro_entry
                && !is_unsafe
                && matches!(
                    name,
                    Some("proc_macro" | "proc_macro_attribute" | "proc_macro_derive")
                )
            {
                continue;
            }
            if name != Some("test") && self.is_test_attr(ctx.module, attr) {
                continue;
            }
            match name {
                Some("naked") => {
                    if !is_unsafe || has_input {
                        self.error(range, "expected `#[unsafe(naked)]`");
                    }
                    if out.naked.replace(range).is_some() {
                        self.error(range, "duplicate naked attribute");
                    }
                }
                Some("panic_handler") => {
                    if is_unsafe || has_input {
                        self.error(range, "malformed panic handler attribute");
                    } else if out.panic_handler.replace(range).is_some() {
                        self.error(range, "duplicate panic handler attribute");
                    }
                }
                Some("export_name") => {
                    let mut diagnostics = Vec::new();
                    let site = self.macro_call_site(ctx);
                    let name = super::attributes::export_name_attr(attr, &site, &mut diagnostics);
                    self.items.diagnostics.extend(diagnostics);
                    out.export_name = out.export_name.or(name.map(|name| (name, range)));
                }
                Some("no_mangle") => {
                    if self.items.edition(ctx.module) == flux_syntax::Edition::E2024 && !is_unsafe {
                        self.error(range, "unsafe attribute used without unsafe");
                    }
                    if has_input
                        || in_extern_block
                        || owner.is_some()
                        || f.generic_param_list().is_some()
                    {
                        self.error(range, "`no_mangle` requires a non-generic free function");
                    } else {
                        out.link_name = f.name().map(|name| Symbol::intern(name.text()));
                    }
                }
                Some("link_section") if !in_extern_block => {
                    out.link_section =
                        super::attributes::link_section_attr(attr, &mut self.items.diagnostics)
                            .or(out.link_section);
                }
                Some("link_name") => {
                    let mut diagnostics = Vec::new();
                    let site = self.macro_call_site(ctx);
                    let name =
                        super::attributes::link_name_attr(attr, Some(&site), &mut diagnostics);
                    self.items.diagnostics.extend(diagnostics);
                    if in_extern_block && out.link_name.is_none() {
                        out.link_name = name;
                    }
                }
                Some("target_feature") => enabled_features.extend(target_feature_attr(
                    attr,
                    f,
                    in_extern_block,
                    &mut self.items.diagnostics,
                )),
                Some("inline") => {
                    out.inline = super::attributes::inline_attr(attr).or(out.inline);
                    if has_target_feature {
                        target_feature_inline(attr, &mut self.items.diagnostics);
                    } else {
                        self.check_item_attr(ctx, attr);
                    }
                }
                Some("cold") => {
                    out.cold |= super::attributes::bare_attr(attr);
                    self.check_item_attr(ctx, attr);
                }
                Some("track_caller") => out.track_caller = true,
                Some("rustc_inherit_overflow_checks") if is_core => {
                    out.inherits_overflow_checks = true;
                }
                Some("rustc_const_unstable") if is_core => out.const_unstable = true,
                Some("rustc_allow_const_fn_unstable") if is_core => out.precise_live_drops = true,
                Some("rustc_intrinsic") if is_builtin => out.intrinsic = true,
                Some("rustc_sized_dispatch") if is_builtin => {
                    let parsed = super::sized_dispatch::parse(attr);
                    if out.sized_dispatch.is_some() || parsed.is_none() {
                        self.error(
                            range,
                            "expected one selector index and two helper identifiers in sized dispatch metadata",
                        );
                    } else {
                        out.sized_dispatch = parsed;
                    }
                }
                Some("rustc_legacy_const_generics") if is_core => {
                    if let Some(positions) = super::attributes::legacy_const_generic_positions(attr)
                    {
                        out.legacy_const_generics = positions;
                    } else {
                        unsupported(
                            &mut self.items.diagnostics,
                            range,
                            "malformed legacy const generic positions",
                        );
                    }
                }
                Some("rustc_do_not_const_check") if is_core => out.do_not_const_check = true,
                _ => {
                    if is_core && let Some(name) = lang_attr(attr) {
                        out.lang = Some(name);
                    } else {
                        self.check_item_attr(ctx, attr);
                    }
                }
            }
        }
        out.target_features = has_target_feature.then(|| enabled_features.into_boxed_slice());
        out
    }

    fn collect_fn(
        &mut self,
        ctx: Ctx,
        f: ast::Fn<'_>,
        extern_block: Option<Abi>,
        owner: Option<Owner>,
    ) -> Option<FunctionId> {
        if let Some(token) = f.default_token() {
            self.items.diagnostics.push(Diagnostic::new(
                token.text_range(),
                "specialization is not supported yet",
            ));
        }
        let in_extern_block = extern_block.is_some();
        if let Some(safe) = f.safe_token() {
            if !in_extern_block {
                self.items.diagnostics.push(Diagnostic::new(
                    safe.text_range(),
                    "`safe` functions are only allowed in extern blocks",
                ));
            } else if f.unsafe_token().is_some() {
                self.items.diagnostics.push(Diagnostic::new(
                    safe.text_range(),
                    "a function cannot be both safe and unsafe",
                ));
            }
        }
        let FnAttrs {
            inherits_overflow_checks,
            const_unstable,
            precise_live_drops,
            intrinsic,
            sized_dispatch,
            mut legacy_const_generics,
            track_caller,
            inline,
            cold,
            do_not_const_check,
            lang,
            mut link_name,
            export_name,
            link_section,
            naked,
            panic_handler,
            target_features,
        } = self.fn_attrs(ctx, f, in_extern_block, owner);
        let vis = self.item_visibility(ctx, f.visibility(), owner);
        let name = f.name()?;
        let (outer, outer_lifetimes): (Vec<Symbol>, Vec<Symbol>) = match f.generic_param_list() {
            Some(_) => self
                .items
                .owner_generics(owner)
                .map_or_else(Default::default, |g| {
                    (
                        g.params.iter().map(|p| p.name).collect(),
                        g.lifetimes.iter().map(|l| l.name).collect(),
                    )
                }),
            None => Default::default(),
        };
        // Where the type parameters `impl Trait` parameter types make
        // start: after its owner's and its own.
        let owner_params = match owner {
            Some(Owner::Trait(t)) => 1 + self.items.traits[t].generics.params.len(),
            Some(Owner::Impl(imp)) => self.items.impls[imp].generics.params.len(),
            None => 0,
        };
        let diagnostics = &mut self.items.diagnostics;
        // How many of the predicates are in the parameter list.
        let mut in_list = 0;
        let mut generics = if in_extern_block {
            collect_generics(
                f.generic_param_list(),
                f.where_clause(),
                Defaults::No,
                diagnostics,
            )
        } else {
            let generics = super::generics::collect_function_generics(
                f.generic_param_list(),
                f.where_clause(),
                diagnostics,
            );
            in_list = generics.1;
            generics.0
        };
        if in_extern_block && !generics.is_empty() {
            let what = if generics.params.iter().all(GenericParam::is_const) {
                "const"
            } else {
                "type"
            };
            diagnostics.push(Diagnostic::new(
                TextRange::new(def_start(f.syntax()), f.syntax().text_range().end()),
                format!("foreign items may not have {what} parameters"),
            ));
        }
        {
            // A method's parameters may not shadow its block's.
            for param in generics.params.iter() {
                if outer.contains(&param.name) {
                    diagnostics.push(Diagnostic::new(
                        param.range,
                        format!(
                            "the name `{}` is already used for a generic parameter in this item's generic parameters",
                            param.name
                        ),
                    ));
                }
            }
            for lifetime in generics.lifetimes.iter() {
                if outer_lifetimes.contains(&lifetime.name) {
                    diagnostics.push(Diagnostic::new(
                        lifetime.range,
                        format!(
                            "lifetime name `{}` shadows a lifetime name that is already in scope",
                            lifetime.name
                        ),
                    ));
                }
            }
        }
        let is_async = f.async_token().is_some();
        if is_async && f.const_token().is_some() {
            diagnostics.push(Diagnostic::new(
                f.syntax().text_range(),
                "functions cannot be both `const` and `async`",
            ));
        }
        if is_async && in_extern_block {
            diagnostics.push(Diagnostic::new(
                f.syntax().text_range(),
                "functions in `extern` blocks cannot be `async`",
            ));
        }
        if in_extern_block && let Some(abi) = f.abi() {
            diagnostics.push(Diagnostic::new(
                abi.syntax().text_range(),
                "functions in `extern` blocks cannot have an `extern` qualifier",
            ));
        }
        let abi = match extern_block {
            Some(abi) => abi,
            None => function_abi(f.abi(), diagnostics),
        };
        if let Some(range) = naked {
            let message = if abi == Abi::Rust {
                Some("naked functions require a non-Rust ABI")
            } else if in_extern_block || f.body().is_none() {
                Some("naked functions require a body")
            } else if f.const_token().is_some() || f.async_token().is_some() {
                Some("naked functions cannot be const or async")
            } else if inline.is_some() || track_caller {
                Some("attribute incompatible with `#[unsafe(naked)]`")
            } else {
                None
            };
            if let Some(message) = message {
                diagnostics.push(Diagnostic::new(range, message));
            }
        }
        if abi.is_c() && track_caller {
            diagnostics.push(Diagnostic::new(
                f.syntax().text_range(),
                "`#[track_caller]` requires Rust ABI",
            ));
        }
        let mut params = Vec::new();
        let mut is_variadic = false;
        let mut has_self = false;
        let mut impl_params = ImplParams {
            first: (owner_params + generics.params.len()) as u32,
            ..ImplParams::default()
        };
        for predicate in &mut generics.predicates[..in_list] {
            super::desugar_bound_impl_params(
                &mut predicate.bound.path,
                &mut impl_params,
                diagnostics,
            );
        }
        impl_params.async_parameter = is_async;
        if let Some(list) = f.param_list() {
            if let Some(param) = list
                .self_param()
                .filter(|p| item_enabled(p.syntax(), diagnostics))
            {
                let range = param.syntax().text_range();
                check_inert_attrs(param.attrs(), diagnostics);
                if owner.is_none() {
                    diagnostics.push(Diagnostic::new(
                        range,
                        "`self` parameter is only allowed in associated functions",
                    ));
                } else {
                    let self_ty = TypeRef::Path(Path::single(kw::SelfUpper));
                    let ty = if let Some(ty) = param.ty() {
                        lower_type(Some(ty), diagnostics)
                    } else {
                        match param.amp_token() {
                            Some(_) => TypeRef::Ref {
                                lifetime: param.lifetime().map(lower_lifetime),
                                amp: param.amp_token().map_or(range, |t| t.text_range()),
                                mutable: param.mut_token().is_some(),
                                pointee: Box::new(self_ty),
                            },
                            None => self_ty,
                        }
                    };
                    params.push(Param {
                        ty,
                        // `self: Box<Self>`'s type, where rustc reports an
                        // invalid one.
                        range: param.ty().map_or(range, |ty| ty.syntax().text_range()),
                        whole: range,
                        name: Some(kw::SelfLower),
                    });
                    has_self = true;
                }
            }
            let enabled_params: Vec<_> = list
                .params()
                .filter(|p| item_enabled(p.syntax(), diagnostics))
                .collect();
            let count = enabled_params.len();
            for (i, param) in enabled_params.into_iter().enumerate() {
                check_inert_attrs(param.attrs(), diagnostics);
                if let Some(dots) = param.dot3_token() {
                    let message = if !in_extern_block && abi == Abi::Rust {
                        Some("`...` is not supported for non-extern functions")
                    } else if !abi.is_c() {
                        Some("variadic functions require a C-compatible ABI")
                    } else if i + 1 != count {
                        Some("`...` must be the last argument of a C-variadic function")
                    } else if !in_extern_block {
                        if !cfg!(any(
                            all(target_arch = "aarch64", target_vendor = "apple"),
                            all(target_arch = "x86_64", target_os = "linux"),
                        )) {
                            Some(
                                "C variadic function definitions are not supported on this target yet",
                            )
                        } else if f.unsafe_token().is_none() {
                            Some("functions with a C variable argument list must be unsafe")
                        } else if param.pat().is_none() {
                            Some("missing pattern for `...` argument")
                        } else if f.const_token().is_some() || f.async_token().is_some() {
                            Some("C variadic functions cannot be const or async")
                        } else if naked.is_some() {
                            Some("C variadic naked functions are not supported yet")
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    match message {
                        Some(message) => {
                            diagnostics.push(Diagnostic::new(dots.text_range(), message))
                        }
                        None => is_variadic = true,
                    }
                    continue;
                }
                let name = match param.pat() {
                    Some(ast::Pat::IdentPat(pat)) => pat.name().map(|n| Symbol::intern(n.text())),
                    _ => None,
                };
                let mut ty = lower_type(param.ty(), diagnostics);
                if in_extern_block {
                    let site = ImplTraitSite::NotAllowed("`extern fn` parameters");
                    reject_impl_trait(&mut ty, site, diagnostics);
                } else {
                    desugar_impl_params(&mut ty, &mut impl_params, diagnostics);
                }
                params.push(Param {
                    ty,
                    range: param
                        .ty()
                        .map_or(param.syntax().text_range(), |t| t.syntax().text_range()),
                    whole: param.syntax().text_range(),
                    name,
                });
            }
        }
        impl_params.append_to(&mut generics, diagnostics);
        let (mut ret, ret_range) = match f.ret_type() {
            Some(ret) => (
                lower_type(ret.ty(), diagnostics),
                ret.ty()
                    .map_or(ret.syntax().text_range(), |t| t.syntax().text_range()),
            ),
            None => (TypeRef::unit(), name.syntax().text_range()),
        };
        let mut opaques = Vec::new();
        if in_extern_block {
            let site = ImplTraitSite::NotAllowed("`extern fn` return types");
            reject_impl_trait(&mut ret, site, diagnostics);
        } else {
            collect_opaques(&mut ret, &mut opaques, diagnostics);
        }
        if is_async && !in_extern_block {
            let mut path = core_path("future", "Future");
            let mut args = vec![None; path.segments.len()];
            *args.last_mut().expect("Future path has a segment") = Some(GenericArgs {
                bounds: Box::default(),
                lifetimes: Box::default(),
                types: Box::default(),
                ranges: Box::default(),
                bindings: Box::new([super::AssocBinding {
                    name: Symbol::intern("Output"),
                    args: None,
                    ty: ret,
                    name_range: ret_range,
                    ty_range: ret_range,
                }]),
                range: ret_range,
                parenthesized: false,
                bound_lifetimes: Box::default(),
            });
            path.args = args.into();
            ret = TypeRef::Opaque(opaques.len() as u32);
            opaques.push(
                super::ImplTraitRef {
                    maybe_unsized: false,
                    edition: f
                        .async_token()
                        .expect("async function has its keyword")
                        .edition(),
                    bounds: Box::new([Bound {
                        bound_lifetimes: Box::default(),
                        path,
                        range: ret_range,
                    }]),
                    lifetimes: Box::default(),
                    captures: None,
                    use_range: ret_range,
                    range: ret_range,
                    name: Symbol::intern("impl Future"),
                }
                .into_opaque(diagnostics),
            );
        }
        let has_body = f.body().is_some();
        if let Some((name, range)) = export_name {
            if !has_body || in_extern_block || owner_params != 0 || !generics.params.is_empty() {
                diagnostics.push(Diagnostic::new(
                    range,
                    "`export_name` requires a defined function without type or const parameters",
                ));
            } else {
                link_name = Some(name);
            }
        }
        if matches!(owner, Some(Owner::Impl(_))) && !has_body {
            diagnostics.push(Diagnostic::new(
                TextRange::new(def_start(f.syntax()), f.syntax().text_range().end()),
                "associated function in `impl` without body",
            ));
        }
        if !has_body
            && !in_extern_block
            && let Some(list) = f.param_list()
        {
            for param in list
                .params()
                .filter(|p| item_enabled(p.syntax(), &mut Vec::new()))
            {
                if let Some(pat) = param.pat()
                    && !matches!(pat, ast::Pat::IdentPat(_) | ast::Pat::WildcardPat(_))
                {
                    diagnostics.push(Diagnostic::new(
                        pat.syntax().text_range(),
                        "patterns aren't allowed in functions without bodies",
                    ));
                }
            }
        }
        if in_extern_block && has_body {
            diagnostics.push(Diagnostic::new(
                name.syntax().text_range(),
                "functions in `extern` blocks cannot have bodies",
            ));
        } else if !in_extern_block && !has_body && owner.is_none() {
            diagnostics.push(Diagnostic::new(
                name.syntax().text_range(),
                "free function without a body",
            ));
        }
        let signature_end = [
            f.ret_type().map(|r| r.syntax()),
            f.param_list().map(|p| p.syntax()),
            Some(name.syntax()),
        ]
        .into_iter()
        .flatten()
        .next()
        .map_or(0, |n| n.text_range().end());
        let sig_end = if has_body {
            f.where_clause()
                .map_or(signature_end, |w| w.syntax().text_range().end())
        } else {
            f.syntax().text_range().end()
        };
        if !legacy_const_generics.is_empty()
            && (legacy_const_generics.len() != generics.params.len()
                || !generics.params.iter().all(|param| param.is_const())
                || owner.is_some()
                || legacy_const_generics
                    .iter()
                    .enumerate()
                    .any(|(i, &position)| {
                        position as usize >= params.len() + legacy_const_generics.len()
                            || legacy_const_generics[..i].contains(&position)
                    }))
        {
            unsupported(
                &mut self.items.diagnostics,
                f.syntax().text_range(),
                "legacy const generic positions do not match the function signature",
            );
            legacy_const_generics = Box::default();
        }
        let intrinsic = if intrinsic {
            let identity = crate::Intrinsic::from_name(name.text());
            if identity.is_none() {
                self.items.diagnostics.push(Diagnostic::new(
                    name.syntax().text_range(),
                    "unknown compiler intrinsic",
                ));
            }
            identity
        } else {
            None
        };
        let id = self.items.functions.alloc(Function {
            def_range: TextRange::new(def_start(f.syntax()), signature_end),
            sig_range: TextRange::new(def_start(f.syntax()), sig_end),
            item_range: TextRange::new(def_start(f.syntax()), f.syntax().text_range().end()),
            param_list: f
                .param_list()
                .map_or(name.syntax().text_range(), |p| p.syntax().text_range()),
            name: Symbol::intern(name.text()),
            generics,
            params: params.into(),
            ret,
            ret_range,
            loc: ItemLoc {
                module: ctx.module,
                file: ctx.file,
                vis,
            },
            is_unsafe: (in_extern_block && f.safe_token().is_none()) || f.unsafe_token().is_some(),
            target_features,
            is_extern: in_extern_block,
            link_name,
            link_section,
            abi,
            is_const: f.const_token().is_some(),
            is_async,
            is_naked: naked.is_some(),
            inherits_overflow_checks,
            const_unstable,
            precise_live_drops,
            intrinsic,
            legacy_const_generics,
            track_caller,
            inline,
            cold,
            do_not_const_check,
            is_variadic,
            owner,
            has_self,
            has_body: has_body && !in_extern_block,
            node: f.syntax().id(),
            name_range: name.syntax().text_range(),
            derived: None,
            ctor: None,
            opaques: opaques.into(),
            macro_scope: self.macro_scope,
        });
        if let Some(metadata) = sized_dispatch {
            if intrinsic == Some(crate::Intrinsic::SizedDispatch) {
                self.items.sized_dispatch_declarations.insert(id, metadata);
            } else {
                self.items.diagnostics.push(Diagnostic::new(
                    f.syntax().text_range(),
                    "sized dispatch metadata requires the sized dispatch intrinsic",
                ));
            }
        }
        self.fn_ids.insert((ctx.file, f.syntax().id()), id);
        if lang.is_some_and(|l| l.as_str() == "panic") {
            self.items.panic_fn = Some(id);
        } else if let Some(lang) = lang {
            self.items.lang_fns.insert(lang, id);
        }
        if let Some(body) = f.body() {
            self.collect_body_items(ctx, body.syntax().id(), BodyOwner::Function(id));
        }
        if let Some(range) = panic_handler {
            self.make_panic_handler(ctx, id, range);
        }
        Some(id)
    }
}
