//! File and macro item collection, followed by derives and constructors.
mod global_allocator;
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

    fn record_macro_path(&mut self, ctx: Ctx, path: ast::Path<'_>, expected: MacroId) {
        let def = &self.items.macros[expected];
        if def.krate == self.items.modules[ctx.module].krate
            || self.items.crates[def.krate.0 as usize].is_core
        {
            return;
        }
        if let Some(lowered) = lower_path(path, &mut Vec::new()) {
            self.macro_paths.push(MacroPathCheck {
                module: ctx.module,
                path: lowered,
                expected,
                file: self.items.real_file(ctx.file),
                range: path.syntax().text_range(),
            });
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

    /// Expands `call`, a macro call in type position.
    fn expand_type_call(
        &mut self,
        ctx: Ctx,
        call: SyntaxNode<'_>,
        diagnostics: &mut Vec<Diagnostic>,
        assoc_root: bool,
    ) -> Option<(flux_syntax::Parse, Option<FileId>)> {
        if self.assoc_proc_replaces_type(ctx, call, assoc_root) {
            return None;
        }
        if let Some(cached) = self.items.body_expansions.get(&(ctx.file, call.id())) {
            return Some((
                self.items.files[&cached.file].parse.clone(),
                Some(cached.file),
            ));
        }
        let path = call.children().find_map(ast::Path::cast)?;
        let def = match macros::resolve::<()>(self.items, path, &[], self.macro_scope, ctx.module) {
            Ok(macros::Resolved::Def(id)) => id,
            Ok(macros::Resolved::Local(_)) => unreachable!("no local macros here"),
            Err(d) => {
                diagnostics.push(d);
                return None;
            }
        };
        self.record_macro_path(ctx, path, def);
        let definition = def;
        let def = &self.items.macros[definition];
        let site = self.macro_call_site(ctx);
        let expansion = macros::expand(
            def,
            call,
            &site,
            flux_syntax::parser::Fragment::Type,
            diagnostics,
        )?;
        let file = self.db.add_expansion(expansion.parse, ctx.file);
        self.items
            .expansion_sites
            .insert(file, (ctx.file, call.id()));
        self.items.body_expansions.insert(
            (ctx.file, call.id()),
            BodyExpansion {
                definition,
                file,
                ctxts: expansion.ctxts,
                fragment: flux_syntax::parser::Fragment::Type,
                asm: expansion.asm,
                included: expansion.included,
                anon_consts: true,
            },
        );
        let shared = self.db.shared(file);
        self.items.insert_file(file, Arc::clone(&shared));
        Some((shared.parse.clone(), Some(file)))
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

    /// Includes keep their own physical file and ranges.
    fn add_macro_source(
        &mut self,
        caller: FileId,
        call_range: TextRange,
        parse: flux_syntax::Parse,
        included_path: Option<PathBuf>,
    ) -> Option<FileId> {
        let Some(path) = included_path else {
            return Some(self.db.add_expansion(parse, caller));
        };
        let edition = self.db.file(caller).edition;
        match self.db.add_inclusion(parse, path, edition) {
            Ok(file) => Some(file),
            Err(message) => {
                self.items
                    .diagnostics
                    .push(Diagnostic::new(call_range, message));
                None
            }
        }
    }

    /// Defines the macro `macro_rules! name { .. }` at `node`, in textual
    /// scope from here on.
    fn define_macro(&mut self, ctx: Ctx, node: SyntaxNode<'_>, export: bool, builtin: bool) {
        let krate = self.items.modules[ctx.module].krate;
        let file =
            node.tokens()
                .find(|token| !token.kind().is_trivia())
                .and_then(|token| node.tree().token_origin(token.index()))
                .and_then(|origin| {
                    self.items.macros.iter().find_map(|(_, def)| {
                        (def.group == origin.source_group()).then_some(def.file)
                    })
                })
                .unwrap_or_else(|| self.items.real_file(ctx.file));
        let Some(def) = MacroDef::from_rules(
            node,
            krate,
            file,
            self.db.file(file).edition,
            builtin,
            &mut self.items.diagnostics,
        ) else {
            return;
        };
        let name = def.name;
        let id = self.items.macros.alloc(def);
        self.macro_scope = Some(self.items.push_macro_scope(self.macro_scope, name, id));
        if export {
            self.items.exported_macros.insert((krate, name), id);
            let krate_data = &self.items.crates[krate.0 as usize];
            if !matches!(
                self.items.macros[id].kind,
                macros::MacroKind::Builtin(
                    macros::Builtin::Asm | macros::Builtin::GlobalAsm | macros::Builtin::NakedAsm
                )
            ) && (krate_data.is_core
                || self.items.modules[krate_data.root].file == FileId::std_root())
            {
                self.items.macro_prelude.insert(name, id);
            }
        }
    }

    /// A macro call in item position: a `macro_rules!` definition, or a
    /// call whose expansion's items are collected as if written here.
    fn collect_macro_call(&mut self, ctx: Ctx, mc: ast::MacroCall<'_>) {
        let is_core = self.items.is_core(ctx.module);
        let (mut export, mut builtin) = (false, false);
        let node = mc.syntax();
        let is_definition = macros::is_macro_rules(node);
        let attrs = crate::cfg::Attrs::new(mc.attrs());
        let mut has_collapse_debuginfo = false;
        for attr in attrs.iter() {
            match attr_name(attr) {
                Some("macro_export") => export = true,
                Some("rustc_builtin_macro") if is_core => builtin = true,
                Some("collapse_debuginfo") if is_definition => {
                    super::attributes::collapse_debuginfo_attr(
                        attr,
                        &mut has_collapse_debuginfo,
                        &mut self.items.diagnostics,
                    );
                }
                // Rustc accepts this legacy spelling with an unused-attribute warning.
                Some("macro_use") if is_definition && super::attributes::bare_attr(attr) => {}
                _ => check_attr(attr, &mut self.items.diagnostics),
            }
        }
        if is_definition {
            self.define_macro(ctx, node, export, builtin);
            return;
        }
        let Some(path) = mc.path() else {
            return;
        };
        let resolved = macros::resolve::<()>(self.items, path, &[], self.macro_scope, ctx.module);
        let def = match resolved {
            Ok(macros::Resolved::Def(id)) => id,
            Ok(macros::Resolved::Local(_)) => unreachable!("no local macros here"),
            Err(d) => {
                let scope = self.macro_scope;
                let following_scope = self.items.defer_macro_scope(scope);
                self.macro_scope = Some(following_scope);
                self.has_deferred_macro_scopes = true;
                self.pending_items.push(PendingItem {
                    kind: PendingItemKind::Macro(None),
                    ctx,
                    node: node.id(),
                    scope,
                    following_scope: Some(following_scope),
                    depth: self.expansion_depth,
                    diagnostic: Some(d),
                });
                return;
            }
        };
        self.collect_resolved_macro_call(ctx, mc, def);
    }

    fn collect_resolved_macro_call(&mut self, ctx: Ctx, mc: ast::MacroCall<'_>, def: MacroId) {
        let path = mc.path().expect("resolved macro path");
        let node = mc.syntax();
        self.record_macro_path(ctx, path, def);
        let def = self.items.macros[def].clone();
        if (self.items).expansion_too_deep(ctx.module, self.expansion_depth) {
            self.items.diagnostics.push(Diagnostic::new(
                node.text_range(),
                format!("recursion limit reached while expanding `{}!`", def.name),
            ));
            return;
        }
        let site = self.macro_call_site(ctx);
        let mut diagnostics = Vec::new();
        if matches!(
            def.kind,
            macros::MacroKind::Builtin(macros::Builtin::GlobalAsm)
        ) {
            let krate = site.krate;
            let contents = macros::global_assembly(node, &site, &mut diagnostics);
            if let Some(contents) = contents {
                self.items.global_assembly.push((krate, contents));
            }
            self.items.diagnostics.extend(diagnostics);
            return;
        }
        let expansion = macros::expand(
            &def,
            node,
            &site,
            flux_syntax::parser::Fragment::Items,
            &mut diagnostics,
        );
        self.items.diagnostics.extend(diagnostics);
        let Some(expansion) = expansion else {
            return;
        };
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
        let shared = self.db.shared(file);
        self.items.insert_file(file, Arc::clone(&shared));
        let items: Vec<NodeId> = shared
            .parse
            .tree()
            .root()
            .children()
            .filter(|c| is_item_kind(c.kind()))
            .map(|c| c.id())
            .collect();
        self.expansion_depth += 1;
        let start = self.items.diagnostics.len();
        self.collect_items(
            Ctx {
                module: ctx.module,
                file,
            },
            &items,
        );
        self.tag(start, file);
        self.expansion_depth -= 1;
    }

    /// Imports have item scope even through modules collected later. Retry
    /// pending calls against completed namespaces with their original textual scope.
    fn collect_pending_items(&mut self, from: super::ItemCounts) {
        let base_map = std::mem::take(&mut self.items.def_map);
        let saved_scope = self.macro_scope;
        let saved_depth = self.expansion_depth;
        // Giving up on a call adds no names, unless an import waited for it.
        let mut names_changed = true;
        while !self.pending_items.is_empty() {
            let imports = (self.items.uses.len(), self.items.macro_imports.len());
            self.collect_pending_macro_imports();
            names_changed |= imports != (self.items.uses.len(), self.items.macro_imports.len());
            if std::mem::take(&mut names_changed) {
                self.items.def_map = base_map.clone();
                let diagnostics = std::mem::take(&mut self.items.diagnostics);
                let imports = self.items.macro_imports.clone();
                crate::def_map::resolve_namespaces(self.items, from);
                self.items.diagnostics = diagnostics;
                self.items.macro_imports = imports;
            }
            let pending = std::mem::take(&mut self.pending_items);
            let mut unresolved = Vec::new();
            let mut progress = false;
            for call in pending {
                let shared = self.db.shared(call.ctx.file);
                let node = shared.parse.tree().node(call.node);
                self.macro_scope = call.scope;
                self.expansion_depth = call.depth;
                let _file = TypesFile::enter(call.ctx.file);
                let start = self.items.diagnostics.len();
                match call.kind {
                    PendingItemKind::DeclarationMacros => {
                        if self.items.has_pending_macro_scope(call.scope) {
                            unresolved.push(call);
                            continue;
                        }
                        self.collect_scoped_item(call.ctx, node);
                    }
                    PendingItemKind::Procedural(owner) => {
                        if self.proc_item_needs_scope(call.ctx, node) {
                            unresolved.push(call);
                            continue;
                        }
                        self.collect_pending_procedural_item(call.ctx, node, owner);
                    }
                    PendingItemKind::Macro(owner) => {
                        let mc = ast::MacroCall::cast(node).expect("pending macro call");
                        let path = mc.path().expect("pending macro path");
                        let Ok(macros::Resolved::Def(def)) = macros::resolve::<()>(
                            self.items,
                            path,
                            &[],
                            call.scope,
                            call.ctx.module,
                        ) else {
                            unresolved.push(call);
                            continue;
                        };
                        if let Some(owner) = owner {
                            self.collect_assoc_macro(call.ctx, owner, mc);
                        } else {
                            self.collect_resolved_macro_call(call.ctx, mc, def);
                        }
                    }
                }
                if let Some(id) = call.following_scope {
                    let scope = &mut self.items.macro_scopes[id];
                    scope.parent = self.macro_scope;
                    scope.pending = false;
                }
                self.tag(start, call.ctx.file);
                progress = true;
            }
            if progress {
                names_changed = true;
                self.pending_items.extend(unresolved);
            } else {
                // An unresolved invocation adds no definitions. Close its
                // position so later calls can resolve in the surviving scope.
                if let Some(index) = unresolved.iter().position(|call| {
                    call.following_scope.is_some()
                        && !self.items.has_pending_macro_scope(call.scope)
                }) {
                    let call = unresolved.remove(index);
                    let id = call.following_scope.expect("deferred item macro");
                    self.items.macro_scopes[id].pending = false;
                    let start = self.items.diagnostics.len();
                    self.items.diagnostics.extend(call.diagnostic);
                    self.tag(start, call.ctx.file);
                    self.pending_items.extend(unresolved);
                    continue;
                }
                for call in unresolved {
                    let start = self.items.diagnostics.len();
                    if let Some(diagnostic) = call.diagnostic {
                        self.items.diagnostics.push(diagnostic);
                    } else {
                        let _file = TypesFile::enter(call.ctx.file);
                        self.macro_scope = call.scope;
                        self.expansion_depth = call.depth;
                        let PendingItemKind::Procedural(owner) = call.kind else {
                            unreachable!("unresolved item macros have a diagnostic");
                        };
                        let shared = self.db.shared(call.ctx.file);
                        let node = shared.parse.tree().node(call.node);
                        self.collect_pending_procedural_item(call.ctx, node, owner);
                    }
                    self.tag(start, call.ctx.file);
                }
            }
        }
        self.collect_pending_macro_imports();
        self.items.def_map = base_map;
        self.macro_scope = saved_scope;
        self.expansion_depth = saved_depth;
    }

    fn collect_pending_body_macros(&mut self, from: super::ItemCounts) {
        if self.pending_body_macros.is_empty() {
            return;
        }
        let base_map = std::mem::take(&mut self.items.def_map);
        let saved_scope = self.macro_scope;
        let saved_depth = self.expansion_depth;
        self.namespace_preview_dirty = true;
        while !self.pending_body_macros.is_empty() {
            if std::mem::take(&mut self.namespace_preview_dirty) {
                // Keep preview diagnostics and import consumption local to
                // this pass. External metadata loads remain recorded.
                self.items.def_map = base_map.clone();
                let diagnostics = std::mem::take(&mut self.items.diagnostics);
                let imports = self.items.macro_imports.clone();
                crate::def_map::resolve_namespaces(self.items, from);
                self.items.diagnostics = diagnostics;
                self.items.macro_imports = imports;
            } else {
                // New modules created without collecting declarations are
                // anonymous blocks. They add empty scopes and cannot change
                // the bindings already resolved by the preview.
                // Grow only between rounds to keep expansion order intact.
                self.items.def_map.resize_scopes(self.items.modules.len());
            }
            let pending = std::mem::take(&mut self.pending_body_macros);
            let mut progress = false;
            for call in pending {
                let key = (call.ctx.file, call.node);
                if self.items.body_expansions.contains_key(&key) {
                    continue;
                }
                self.macro_scope = call.scope;
                self.expansion_depth = call.depth;
                let shared = self.db.shared(call.ctx.file);
                let _file = TypesFile::enter(call.ctx.file);
                self.collect_body_node(call.ctx, shared.parse.tree().node(call.node), call.owner);
                progress |= self.items.body_expansions.contains_key(&key);
            }
            // Unknown macros retain their ordinary body-lowering diagnostics.
            // Retrying without any newly collected expansion cannot reveal more.
            if !progress {
                self.pending_body_macros.clear();
                break;
            }
        }
        self.items.def_map = base_map;
        self.macro_scope = saved_scope;
        self.expansion_depth = saved_depth;
    }

    fn visibility(&mut self, ctx: Ctx, vis: Option<ast::Visibility<'_>>) -> Visibility {
        // An item in a block is private to the module the block is in, as
        // in rustc: blocks scope names, not privacy.
        let ctx = Ctx {
            module: self.items.named_module(ctx.module),
            ..ctx
        };
        let private = Visibility::Module(ctx.module);
        let Some(vis) = vis else {
            return private;
        };
        if vis.l_paren_token().is_none() {
            return Visibility::Public;
        }
        let module = &self.items.modules[ctx.module];
        if vis.crate_token().is_some() {
            Visibility::Crate(module.krate)
        } else if vis.self_token().is_some() {
            private
        } else if vis.super_token().is_some() {
            match module.parent {
                Some(parent) => Visibility::Module(parent),
                None => {
                    let range = vis
                        .super_token()
                        .map_or(vis.syntax().text_range(), |t| t.text_range());
                    let message = "too many leading `super` keywords within `crate`";
                    self.items.diagnostics.push(Diagnostic::new(range, message));
                    private
                }
            }
        } else {
            self.restricted_visibility(ctx, vis).unwrap_or(private)
        }
    }

    /// `pub(in path)`: visible in an ancestor module, named by `path`.
    fn restricted_visibility(&mut self, ctx: Ctx, vis: ast::Visibility<'_>) -> Option<Visibility> {
        let path = lower_path(vis.path()?, &mut self.items.diagnostics)?;
        let whole = vis.path()?.syntax().text_range();
        let mut module = match path.anchor {
            PathAnchor::Crate => self.items.module_of(self.items.modules[ctx.module].krate),
            PathAnchor::DefinitionCrate(id) => self.items.module_of(id),
            PathAnchor::SelfModule => ctx.module,
            PathAnchor::Super(n) => {
                let mut module = ctx.module;
                for _ in 0..n {
                    module = self.items.modules[module].parent?;
                }
                module
            }
            // `pub(in self)`
            PathAnchor::Plain if path.as_name() == Some(kw::SelfLower) => {
                return Some(Visibility::Module(ctx.module));
            }
            PathAnchor::Plain | PathAnchor::Global
                if path
                    .edition
                    .unwrap_or_else(|| self.items.edition(ctx.module))
                    == flux_syntax::Edition::E2015 =>
            {
                self.items.module_of(self.items.modules[ctx.module].krate)
            }
            PathAnchor::Plain | PathAnchor::Global => {
                let message =
                    "relative paths are not supported in visibilities in 2018 edition or later";
                self.items.diagnostics.push(Diagnostic::new(whole, message));
                return None;
            }
        };
        for (i, &name) in path.segments.iter().enumerate() {
            let child = self
                .items
                .modules
                .iter()
                .find(|(_, m)| m.parent == Some(module) && m.name == name);
            match child {
                Some((id, _)) => module = id,
                None => {
                    let message =
                        format!("cannot find `{name}` in {}", self.items.module_desc(module));
                    let range = path.range(i, whole);
                    self.items.diagnostics.push(Diagnostic::new(range, message));
                    return None;
                }
            }
        }
        let vis = Visibility::Module(module);
        if !self.items.is_visible(vis, ctx.module) {
            let message = "visibilities can only be restricted to ancestor modules";
            self.items.diagnostics.push(Diagnostic::new(whole, message));
            return None;
        }
        Some(vis)
    }

    /// The visibility of an associated item: as written in an inherent
    /// `impl` block, and the trait's in a trait or its `impl` blocks,
    /// where none may be written.
    fn item_visibility(
        &mut self,
        ctx: Ctx,
        vis: Option<ast::Visibility<'_>>,
        owner: Option<Owner>,
    ) -> Visibility {
        let trait_vis = match owner {
            Some(Owner::Trait(t)) => self.items.traits[t].loc.vis,
            Some(Owner::Impl(imp)) if self.items.impls[imp].trait_ref.is_some() => {
                Visibility::Public
            }
            _ => return self.visibility(ctx, vis),
        };
        if let Some(vis) = vis {
            self.items.diagnostics.push(Diagnostic::new(
                vis.syntax().text_range(),
                "visibility qualifiers are not permitted here",
            ));
        }
        trait_vis
    }

    fn collect_generated_items(&mut self, ctx: Ctx, range: TextRange, source: String) {
        let parse = flux_syntax::parse_expansion_with_edition(
            source.into_boxed_str(),
            &[],
            range,
            flux_syntax::parser::Fragment::Items,
            self.items.edition(ctx.module),
        );
        let file = self.db.add_expansion(parse, ctx.file);
        let shared = self.db.shared(file);
        self.items.insert_file(file, shared.clone());
        let nodes = shared
            .parse
            .root()
            .children()
            .filter(|node| is_item_kind(node.kind()))
            .map(|node| node.id())
            .collect::<Vec<_>>();
        let start = self.items.diagnostics.len();
        self.collect_items(
            Ctx {
                module: ctx.module,
                file,
            },
            &nodes,
        );
        self.tag(start, file);
    }

    fn macro_call_site(&self, ctx: Ctx) -> macros::CallSite<'_> {
        macros::CallSite {
            items: self.items,
            krate: self.items.modules[ctx.module].krate,
            module: ctx.module,
            scope: self.macro_scope,
            real_file: self.items.real_file(ctx.file),
            outermost_call: None,
            read_text: SourceDb::read_include_str,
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

    fn collect_module(&mut self, ctx: Ctx, m: ast::Module<'_>) {
        // Macros defined in a module are in scope until its end, or
        // after it too with `#[macro_use]`.
        let mut macro_use = false;
        let mut path = None;
        let mut invalid_path = false;
        let attrs = crate::cfg::Attrs::new(m.attrs());
        for attr in attrs.iter() {
            if attr_name(attr) == Some("macro_use") {
                if attr.meta().is_some_and(|m| {
                    m.token_tree().is_none() && m.eq_token().is_none() && m.unsafe_token().is_none()
                }) {
                    macro_use = true;
                } else {
                    self.items.diagnostics.push(Diagnostic::new(
                        attr.syntax().text_range(),
                        "arguments to `macro_use` are not allowed here",
                    ));
                }
            } else if attr_name(attr) == Some("path") {
                let range = attr.syntax().text_range();
                if path.is_some() {
                    self.items.diagnostics.push(Diagnostic::new(
                        range,
                        "duplicate path attributes are not supported yet",
                    ));
                    invalid_path = true;
                    continue;
                }
                let literal = attr
                    .meta()
                    .filter(|meta| {
                        meta.unsafe_token().is_none()
                            && meta.eq_token().is_some()
                            && meta.token_tree().is_none()
                    })
                    .and_then(|meta| meta.expr())
                    .and_then(|expr| match expr {
                        ast::Expr::Literal(literal) => Some(literal),
                        _ => None,
                    })
                    .and_then(|literal| literal.value())
                    .filter(|token| token.kind() == SyntaxKind::STRING);
                match literal.map(|token| crate::literal::unescape_str(token.text())) {
                    Some(Ok(value)) => path = Some(PathBuf::from(value)),
                    value => {
                        let message = value
                            .and_then(Result::err)
                            .unwrap_or_else(|| "expected a string literal in `path`".into());
                        self.items.diagnostics.push(Diagnostic::new(range, message));
                        invalid_path = true;
                    }
                }
            } else if attr_name(attr) == Some("debugger_visualizer") {
                super::attributes::check_debugger_visualizer(
                    attr,
                    self.db.file(self.items.real_file(ctx.file)),
                    &self.items.crates[self.items.modules[ctx.module].krate.0 as usize],
                    &mut self.items.diagnostics,
                );
            } else {
                check_attr(attr, &mut self.items.diagnostics);
            }
        }
        if invalid_path {
            return;
        }
        let outer_scope = self.macro_scope;
        self.collect_module_inner(ctx, m, path, &mut macro_use);
        if !macro_use {
            self.macro_scope = outer_scope;
        }
    }

    fn module_dir(&self, ctx: Ctx) -> (&FsPath, Option<ModuleDirKind>) {
        let parent = &self.items.modules[ctx.module];
        let file = self.items.real_file(ctx.file);
        let source = self.db.file(file);
        let kind = self.module_dir_kinds.get(&ctx.module).copied();
        if source.range_base != 0 && self.items.real_file(parent.file) != file {
            // An include starts a new directory at the included source file.
            (
                source.path.parent().unwrap_or_else(|| FsPath::new("")),
                kind.filter(|k| *k == ModuleDirKind::Block),
            )
        } else {
            (&parent.dir, kind)
        }
    }

    fn collect_module_inner(
        &mut self,
        ctx: Ctx,
        m: ast::Module<'_>,
        path: Option<PathBuf>,
        macro_use: &mut bool,
    ) {
        let vis = self.visibility(ctx, m.visibility());
        let Some(name) = m.name() else {
            return;
        };
        let name_text = name.text();
        let inline = m.item_list().is_some();
        let (parent_dir, parent_dir_kind) = self.module_dir(ctx);
        let unowned = parent_dir_kind == Some(ModuleDirKind::Block);
        if unowned && !inline && path.is_none() {
            let range = TextRange::new(def_start(m.syntax()), m.syntax().text_range().end());
            self.items.diagnostics.push(Diagnostic::new(
                range,
                "cannot declare a file module inside a block unless it has a path attribute",
            ));
            return;
        }
        let def_range = TextRange::new(def_start(m.syntax()), name.syntax().text_range().end());
        let mut child_dir = parent_dir.join(name_text);
        let mut child_dir_kind = None;
        let krate = self.items.modules[ctx.module].krate;
        let path = path.map(|path| path_attribute_dir(parent_dir, parent_dir_kind).join(path));
        let file = if !inline {
            let path = if let Some(path) = path {
                // Explicitly named files own their containing directory, even
                // when the target is not named mod.rs or the module is renamed.
                child_dir = path
                    .parent()
                    .unwrap_or_else(|| FsPath::new(""))
                    .to_path_buf();
                path
            } else {
                let flat = parent_dir.join(format!("{name_text}.rs"));
                let nested = child_dir.join("mod.rs");
                match (self.db.exists(&flat), self.db.exists(&nested)) {
                    (true, false) => {
                        child_dir_kind = Some(ModuleDirKind::FlatFile);
                        flat
                    }
                    (false, true) => nested,
                    (true, true) => {
                        let message = format!(
                            "file for module `{name_text}` found at both \"{}\" and \"{}\"",
                            flat.display(),
                            nested.display()
                        );
                        self.items
                            .diagnostics
                            .push(Diagnostic::new(def_range, message));
                        return;
                    }
                    (false, false) => {
                        self.items.diagnostics.push(Diagnostic::new(
                            def_range,
                            format!("file not found for module `{name_text}`"),
                        ));
                        return;
                    }
                }
            };
            // Compare physical paths only for recursion detection. Keep the
            // requested path and unmodified bytes in SourceDb for diagnostics.
            let physical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let mut ancestor = Some(ctx.module);
            let mut depth = 0;
            while let Some(id) = ancestor {
                let module = &self.items.modules[id];
                let source = self.db.real_file(module.file);
                let source = self.physical_paths.entry(source).or_insert_with(|| {
                    let source = &self.db.file(source).path;
                    std::fs::canonicalize(source).unwrap_or_else(|_| source.clone())
                });
                depth += 1;
                if *source == physical || depth >= 128 {
                    self.items.diagnostics.push(Diagnostic::new(
                        def_range,
                        "recursive module loading or module nesting limit reached",
                    ));
                    return;
                }
                ancestor = module.parent;
            }
            let file = match self
                .db
                .load_with_edition(&path, self.db.file(ctx.file).edition)
            {
                Ok(file) => file,
                Err(message) => {
                    self.items
                        .diagnostics
                        .push(Diagnostic::new(def_range, message));
                    return;
                }
            };
            let cfg = self.items.crates[krate.0 as usize].cfg.clone();
            let file = self.db.configured_file(file, cfg);
            // Target inner cfg must run before allocating a visible name.
            let start = self.items.diagnostics.len();
            let shared = self.db.shared(file);
            let enabled = item_enabled(shared.parse.root(), &mut self.items.diagnostics);
            self.tag(start, file);
            if !enabled {
                return;
            }
            Some(file)
        } else {
            if let Some(path) = path {
                child_dir = path;
            } else if unowned {
                child_dir_kind = Some(ModuleDirKind::Block);
            }
            None
        };
        let module = self.items.alloc_module(Module {
            name: Symbol::intern(name_text),
            parent: Some(ctx.module),
            krate,
            file: file.unwrap_or(ctx.file),
            dir: child_dir,
            vis,
            def_range,
            block: None,
        });
        if let Some(kind) = child_dir_kind {
            self.module_dir_kinds.insert(module, kind);
        }
        self.items
            .module_declarations
            .insert(module, (ctx.file, m.syntax().id()));
        if let Some(list) = m.item_list() {
            *macro_use |= crate::cfg::Attrs::new(list.attrs()).iter().any(|attr| {
                attr_name(attr) == Some("macro_use") && super::attributes::bare_attr(attr)
            });
            check_inner_attrs(
                list.attrs(),
                false,
                false,
                false,
                self.db.file(self.items.real_file(ctx.file)),
                &self.items.crates[krate.0 as usize],
                &mut self.items.diagnostics,
            );
            let items: Vec<NodeId> = list.items().map(|i| i.syntax().id()).collect();
            self.collect_items(
                Ctx {
                    module,
                    file: ctx.file,
                },
                &items,
            );
        } else if let Some(file) = file {
            let shared = self.db.shared(file);
            let source = ast::SourceFile::cast(shared.parse.root()).expect("source file root");
            *macro_use |= crate::cfg::Attrs::new(source.attrs()).iter().any(|attr| {
                attr_name(attr) == Some("macro_use") && super::attributes::bare_attr(attr)
            });
            self.collect_file(module, file);
        }
    }

    fn collect_use(&mut self, ctx: Ctx, u: ast::Use<'_>) {
        check_attrs(u.attrs(), &mut self.items.diagnostics);
        let vis = self.visibility(ctx, u.visibility());
        if let Some(tree) = u.use_tree() {
            let prefix = Path {
                edition: None,
                bare_trait_object: None,
                anchor: PathAnchor::Plain,
                qself: None,
                segments: Box::default(),
                ranges: Box::default(),
                anchor_ranges: Box::default(),
                args: Box::default(),
            };
            self.collect_use_tree(ctx, vis, &prefix, tree);
        }
    }

    /// Flattens `use a::{b, c::d as e, f::*}` into one import per name.
    fn collect_use_tree(
        &mut self,
        ctx: Ctx,
        vis: Visibility,
        prefix: &Path,
        tree: ast::UseTree<'_>,
    ) {
        let range = tree.syntax().text_range();
        let mut path = prefix.clone();
        if let Some(p) = tree.path() {
            let Some(mut p) = lower_path(p, &mut self.items.diagnostics) else {
                return;
            };
            // `self` alone is a binding in expressions and at the end of
            // imports, but `use self::{...}` anchors the entire group.
            if tree.use_tree_list().is_some()
                && prefix.anchor == PathAnchor::Plain
                && prefix.segments.is_empty()
                && p.anchor == PathAnchor::Plain
                && *p.segments == [kw::SelfLower]
            {
                p.anchor = PathAnchor::SelfModule;
                p.segments = Box::default();
                p.ranges = Box::default();
            }
            if prefix.segments.is_empty() && prefix.anchor == PathAnchor::Plain {
                path = p;
            } else if p.anchor == PathAnchor::Plain {
                let segments: Vec<Symbol> = prefix
                    .segments
                    .iter()
                    .chain(p.segments.iter())
                    .copied()
                    .collect();
                let ranges: Vec<TextRange> = prefix
                    .ranges
                    .iter()
                    .chain(p.ranges.iter())
                    .copied()
                    .collect();
                path.segments = segments.into();
                path.ranges = ranges.into();
            } else if let (
                true,
                PathAnchor::SelfModule | PathAnchor::Super(_),
                PathAnchor::Super(m),
            ) = (prefix.segments.is_empty(), prefix.anchor, p.anchor)
            {
                // `use super::{super::x}` is `use super::super::x`.
                let n = match prefix.anchor {
                    PathAnchor::Super(n) => n,
                    _ => 0,
                };
                p.anchor = PathAnchor::Super(n + m);
                p.anchor_ranges = prefix
                    .anchor_ranges
                    .iter()
                    .chain(p.anchor_ranges.iter())
                    .copied()
                    .collect();
                path = p;
            } else {
                let message = "`crate`, `self` and `super` can only start a path";
                self.items.diagnostics.push(Diagnostic::new(range, message));
                return;
            }
        }
        if tree.star_token().is_some() {
            if path
                .edition
                .unwrap_or_else(|| self.items.edition(ctx.module))
                == flux_syntax::Edition::E2015
                && path.anchor == PathAnchor::Plain
            {
                path.anchor = PathAnchor::Global;
            }
            self.items.uses.push(Use {
                module: ctx.module,
                file: ctx.file,
                vis,
                path,
                kind: UseKind::Glob,
                range,
            });
            return;
        }
        let list = tree.use_tree_list();
        if let Some(list) = list
            && list.use_trees().next().is_some()
        {
            for child in list.use_trees() {
                self.collect_use_tree(ctx, vis, &path, child);
            }
            return;
        }
        // An empty list names nothing, but its path has to resolve, as
        // that of `{self as _}` does.
        let empty = list.is_some();
        if empty && path.segments.is_empty() {
            return;
        }
        if path
            .edition
            .unwrap_or_else(|| self.items.edition(ctx.module))
            == flux_syntax::Edition::E2015
            && path.anchor == PathAnchor::Plain
        {
            path.anchor = PathAnchor::Global;
        }
        // `use m::{self};` imports the module `m`.
        let written_self = path.segments.last() == Some(&kw::SelfLower);
        let module_only = written_self || empty;
        if written_self {
            let mut segments = path.segments.to_vec();
            segments.pop();
            path.segments = segments.into();
            let mut ranges = path.ranges.to_vec();
            ranges.pop();
            path.ranges = ranges.into();
        }
        let anonymous = empty
            || tree
                .rename()
                .is_some_and(|rename| rename.underscore_token().is_some());
        let rename = match tree.rename() {
            Some(rename) => rename.name().map(|name| Symbol::intern(name.text())),
            None => None,
        };
        let Some(name) = rename.or_else(|| path.segments.last().copied()) else {
            let message = "imports need to be explicitly named";
            self.items.diagnostics.push(Diagnostic::new(range, message));
            return;
        };
        let kind = if anonymous {
            UseKind::Anonymous { module_only }
        } else if module_only {
            UseKind::Module(name)
        } else {
            UseKind::Named(name)
        };
        let import = Use {
            module: ctx.module,
            file: ctx.file,
            vis,
            path,
            kind,
            range,
        };
        self.collect_scoped_import(import, self.macro_scope);
    }

    fn collect_scoped_import(&mut self, import: Use, scope: Option<MacroScopeId>) {
        // `use m;` of a `macro_rules!` macro in textual scope makes it
        // nameable by path, as `crate::m!` and so on.
        if let (UseKind::Named(name), PathAnchor::Plain, [only]) =
            (import.kind, import.path.anchor, &import.path.segments[..])
        {
            match self.items.textual_macro(scope, *only) {
                macros::TextualMacro::Defined(def) => {
                    self.items.macro_imports.push(MacroImport {
                        module: import.module,
                        name,
                        def,
                        vis: import.vis,
                        file: import.file,
                        range: import.range,
                    });
                    return;
                }
                macros::TextualMacro::Pending => {
                    self.pending_macro_imports
                        .push((import, scope.expect("pending macro import scope")));
                    return;
                }
                macros::TextualMacro::Missing => {}
            }
        }
        self.items.uses.push(import);
    }

    fn collect_pending_macro_imports(&mut self) {
        for (import, scope) in std::mem::take(&mut self.pending_macro_imports) {
            self.collect_scoped_import(import, Some(scope));
        }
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

    /// The items declared in the blocks of `owner`'s body at `node` in
    /// `ctx.file`. Each block with items
    /// becomes a module inside `ctx.module`.
    fn collect_body_items(&mut self, ctx: Ctx, node: NodeId, owner: BodyOwner) {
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

    fn block_has_items(block: SyntaxNode<'_>) -> bool {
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
    fn collect_block(&mut self, ctx: Ctx, node: NodeId, owner: Option<BodyOwner>) {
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
    fn collect_body_node(&mut self, ctx: Ctx, node: SyntaxNode<'_>, owner: Option<BodyOwner>) {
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
    fn collect_body_expansion_consts(&mut self) {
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
    fn collect_legacy_consts(&mut self) {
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
    fn collect_assoc_anon_consts(&mut self, ctx: Ctx, owner: AssocOwner, nodes: &[NodeId]) {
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

    fn anon_self_is_generic(&self, owner: Owner) -> bool {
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
    fn collect_anon_consts(&mut self, ctx: Ctx, node: NodeId) {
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

    fn anon_walk(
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
    fn anon_const(
        &mut self,
        file: FileId,
        expr: ast::Expr<'_>,
        what: AnonUse,
        scope: &AnonScope,
        counts: &mut rustc_hash::FxHashMap<Symbol, u32>,
    ) {
        let expr = const_expr_root(expr);
        if (what == AnonUse::Arg && super::negative_const_arg(expr).is_some())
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

    fn collect_const(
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
    fn collect_static(&mut self, ctx: Ctx, st: ast::Static<'_>, foreign: bool) {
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
                if foreign || !super::attributes::bare_attr(attr) {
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
                    export_symbol = super::attributes::export_name_attr(attr, &site, diagnostics)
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
                    link_section =
                        super::attributes::link_section_attr(attr, diagnostics).or(link_section);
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
                    let name = super::attributes::link_name_attr(attr, Some(&site), diagnostics);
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

    fn collect_extern_macros(
        &mut self,
        ctx: Ctx,
        attr: ast::Attr<'_>,
        krate: CrateId,
        target: CrateId,
    ) {
        let Some(meta) = attr.meta() else { return };
        let range = attr.syntax().text_range();
        let malformed = || Diagnostic::new(range, "malformed `macro_use` attribute input");
        if meta.eq_token().is_some() || meta.unsafe_token().is_some() {
            self.items.diagnostics.push(malformed());
            return;
        }
        if ctx.module != self.items.crates[krate.0 as usize].root {
            self.items.diagnostics.push(Diagnostic::new(
                range,
                "an extern crate loading macros must be at the crate root",
            ));
            return;
        }
        let mut exported: Vec<_> = self
            .items
            .exported_macros
            .iter()
            .filter_map(|(&(owner, name), &id)| (owner == target).then_some((name, id)))
            .collect();
        if let Some(scope) = self
            .items
            .def_map
            .scopes
            .get(self.items.module_of(target).index())
        {
            exported.extend(
                scope
                    .macros
                    .iter()
                    .filter_map(|(&name, binding)| match binding.def {
                        crate::def_map::Def::Macro(id) if binding.vis == Visibility::Public => {
                            Some((name, id))
                        }
                        _ => None,
                    }),
            );
        }
        if let Some(tree) = meta.token_tree() {
            let mut tokens = Vec::new();
            macros::tt::tokens_of(tree.syntax(), &mut tokens);
            let [open, names @ .., close] = tokens.as_slice() else {
                self.items.diagnostics.push(malformed());
                return;
            };
            if open.kind != SyntaxKind::L_PAREN || close.kind != SyntaxKind::R_PAREN {
                self.items.diagnostics.push(malformed());
                return;
            }
            let mut selected = Vec::new();
            for pair in names.chunks(2) {
                let name = &pair[0];
                if name.kind != SyntaxKind::IDENT
                    || pair
                        .get(1)
                        .is_some_and(|comma| comma.kind != SyntaxKind::COMMA)
                {
                    self.items.diagnostics.push(malformed());
                    return;
                }
                let spelling = name.text.as_str();
                let symbol = Symbol::intern(spelling.strip_prefix("r#").unwrap_or(spelling));
                if let Some(&entry) = exported.iter().rev().find(|(name, _)| *name == symbol) {
                    selected.push(entry);
                } else {
                    self.items.diagnostics.push(Diagnostic::new(
                        name.range(),
                        format!("imported macro `{symbol}` not found"),
                    ));
                }
            }
            exported = selected;
        } else {
            // Hash table order depends on when symbols were interned. Keep the
            // archive stable without changing which import wins for a name.
            exported.sort_by_key(|(name, _)| name.as_str());
        }
        self.items.crates[krate.0 as usize]
            .macro_use
            .extend(exported);
    }

    /// `extern crate alloc;`: `alloc` may be named by path, as rustc's
    /// `alloc` may once declared. `core` always may.
    fn collect_extern_crate(&mut self, ctx: Ctx, e: ast::ExternCrate<'_>) {
        let range = e.syntax().text_range();
        let Some(name) = e.name_ref() else {
            return;
        };
        let name = Symbol::intern(name.text());
        let krate = self.items.modules[ctx.module].krate;
        let alias = match e.rename() {
            Some(rename) if rename.underscore_token().is_some() => None,
            Some(rename) => {
                let Some(alias) = rename.name() else {
                    return;
                };
                Some(Symbol::intern(alias.text()))
            }
            None => Some(name),
        };
        if name == kw::SelfLower && e.rename().is_none() {
            self.items.diagnostics.push(Diagnostic::new(
                range,
                "`extern crate self;` requires renaming",
            ));
            return;
        }
        let own = &self.items.crates[krate.0 as usize];
        let target = if name == kw::SelfLower {
            Some(krate)
        } else {
            None
        }
        .or_else(|| {
            own.dependencies
                .iter()
                .find(|(alias, _)| *alias == name)
                .map(|(_, target)| *target)
        })
        .or_else(|| {
            self.items
                .crates
                .iter()
                .enumerate()
                .find(|(i, c)| {
                    (*i as u32) < krate.0
                        && c.name == name
                        && (c.is_core || name == sym::std || name.as_str() == "proc_macro")
                })
                .map(|(i, _)| CrateId(i as u32))
        });
        let Some(target) = target else {
            self.items.diagnostics.push(Diagnostic::new(
                range,
                format!("can't find crate for `{name}`"),
            ));
            return;
        };
        if target != krate {
            self.items.load_extern(krate, target);
        }
        let attrs = crate::cfg::Attrs::new(e.attrs());
        for attr in attrs.iter() {
            if attr_name(attr) == Some("macro_use") {
                self.collect_extern_macros(ctx, attr, krate, target);
            } else {
                check_attr(attr, &mut self.items.diagnostics);
            }
        }
        let vis = self.visibility(ctx, e.visibility());
        // An underscore alias loads the crate (and any macro_use imports)
        // without introducing a lexical or extern-prelude binding.
        let Some(alias) = alias else {
            return;
        };
        let root = self.items.crates[krate.0 as usize].root;
        if ctx.module == root && e.rename().is_some() {
            self.items.crates[krate.0 as usize]
                .extern_aliases
                .push((alias, target));
        }
        if ctx.module == root
            && e.rename().is_none()
            && (name == sym::alloc || name == sym::std || name.as_str() == "proc_macro")
        {
            self.items.crates[krate.0 as usize].externs.push(name);
        }
        self.items.uses.push(Use {
            module: ctx.module,
            file: ctx.file,
            vis,
            path: Path {
                edition: None,
                bare_trait_object: None,
                anchor: PathAnchor::DefinitionCrate(target),
                qself: None,
                segments: Box::default(),
                ranges: Box::default(),
                anchor_ranges: Box::default(),
                args: Box::default(),
            },
            kind: UseKind::Module(alias),
            range,
        });
    }

    fn is_derive_attr(&self, ctx: Ctx, attr: ast::Attr<'_>) -> bool {
        attr_name(attr) == Some("derive")
            || self.resolves_builtin_attr(ctx.module, attr, macros::Builtin::Derive)
    }

    fn is_test_attr(&self, module: ModuleId, attr: ast::Attr<'_>) -> bool {
        attr_name(attr) == Some("test")
            || self.resolves_builtin_attr(module, attr, macros::Builtin::Test)
    }

    fn scoped_item_enabled(
        &mut self,
        ctx: Ctx,
        node: SyntaxNode<'_>,
        free_test_function: Option<bool>,
    ) -> bool {
        let mut diagnostics = Vec::new();
        let enabled =
            item_enabled_with_test_context(node, &mut diagnostics, free_test_function, |attr| {
                self.is_test_attr(ctx.module, attr)
            });
        self.items.diagnostics.extend(diagnostics);
        enabled
    }

    fn resolves_builtin_attr(
        &self,
        module: ModuleId,
        attr: ast::Attr<'_>,
        builtin: macros::Builtin,
    ) -> bool {
        // No macro can shadow these, which are most attributes.
        if matches!(
            attr_name(attr),
            Some(
                "allow"
                    | "cfg"
                    | "cold"
                    | "deny"
                    | "deprecated"
                    | "doc"
                    | "expect"
                    | "inline"
                    | "must_use"
                    | "non_exhaustive"
                    | "repr"
                    | "track_caller"
                    | "warn"
            )
        ) {
            return false;
        }
        let Some(path) = attr.meta().and_then(|m| m.path()) else {
            return false;
        };
        let Some(path) = lower_path(path, &mut Vec::new()) else {
            return false;
        };
        matches!(macros::resolve_predecessor(self.items,module,&path,crate::def_map::Ns::Macros),
            Some(crate::def_map::Resolved::Def(crate::def_map::Def::Macro(id)))
            if self.items.macros[id].kind.builtin() == Some(builtin))
    }

    /// Reads the attributes of a struct, union or enum, and reports those
    /// it cannot have.
    fn adt_attrs(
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
    fn register_adt(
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

    fn collect_struct(&mut self, ctx: Ctx, s: ast::Struct<'_>) {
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

    fn collect_union(&mut self, ctx: Ctx, s: ast::Union<'_>) {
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
    fn collect_fields(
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

    fn collect_enum(&mut self, ctx: Ctx, e: ast::Enum<'_>) {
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
    fn make_ctors(&mut self) {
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

    fn expand_derives(&mut self) {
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
    fn derive(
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

    fn collect_extern_block(&mut self, ctx: Ctx, block: ast::ExternBlock<'_>) {
        let edition = self.db.file(ctx.file).edition;
        let diagnostics = &mut self.items.diagnostics;
        let attrs = crate::cfg::Attrs::new(block.attrs());
        diagnostics.extend(
            attrs
                .errors
                .iter()
                .map(|(range, message)| Diagnostic::new(*range, message.clone())),
        );
        for attr in attrs.iter() {
            if attr_name(attr) == Some("link") {
                if let Some(library) = super::attributes::link_attr(attr, diagnostics)
                    && !self.items.native_libraries.contains(&library)
                {
                    self.items.native_libraries.push(library);
                }
            } else {
                super::attributes::check_attr(attr, diagnostics);
            }
        }
        let abi = block.abi();
        let block_abi = abi.map_or(Abi::C, |abi| function_abi(Some(abi), diagnostics));
        if edition == flux_syntax::Edition::E2024 && block.unsafe_token().is_none() {
            let range = abi.map_or(block.syntax().text_range(), |a| a.syntax().text_range());
            diagnostics.push(Diagnostic::new(
                range,
                "`extern` blocks must be `unsafe` in edition 2024",
            ));
        }
        let Some(list) = block.extern_item_list() else {
            return;
        };
        for item in list.items() {
            if !item_enabled(item.syntax(), &mut self.items.diagnostics) {
                continue;
            }
            self.collect_extern_item(ctx, block_abi, item);
        }
    }

    fn collect_extern_item(&mut self, ctx: Ctx, abi: Abi, item: ast::Item<'_>) {
        match item {
            ast::Item::Fn(f) => {
                self.collect_fn(ctx, f, Some(abi), None);
            }
            ast::Item::Static(st) => self.collect_static(ctx, st, true),
            ast::Item::MacroCall(call) => {
                self.collect_assoc_macro(ctx, AssocOwner::Extern(abi), call)
            }
            _ => self.items.diagnostics.push(Diagnostic::new(
                item.syntax().text_range(),
                "only functions and statics can be declared in `extern` blocks",
            )),
        }
    }
}
