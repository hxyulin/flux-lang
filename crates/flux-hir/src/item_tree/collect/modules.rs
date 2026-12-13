//! Module, visibility, `use`, `extern crate`, and `extern` block collection.

use super::*;

impl Collector<'_> {
    pub(super) fn visibility(&mut self, ctx: Ctx, vis: Option<ast::Visibility<'_>>) -> Visibility {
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
    pub(super) fn restricted_visibility(
        &mut self,
        ctx: Ctx,
        vis: ast::Visibility<'_>,
    ) -> Option<Visibility> {
        let path = lower_path(vis.path()?, &mut self.items.diagnostics)?;
        let whole = vis.path()?.syntax().text_range();
        let mut module = match path.anchor {
            PathAnchor::Crate => self.items.module_of(self.items.modules[ctx.module].krate),
            PathAnchor::DefinitionCrate(id) => self.items.module_of(id),
            PathAnchor::SelfModule => ctx.module,
            PathAnchor::Super(n) => {
                let mut module = ctx.module;
                for k in 0..n {
                    match self.items.modules[module].parent {
                        Some(parent) => module = parent,
                        None => {
                            let range =
                                path.anchor_ranges.get(k as usize).copied().unwrap_or(whole);
                            let message = format!(
                                "too many leading `super` keywords within `{}`",
                                self.items.module_path(ctx.module)
                            );
                            self.items.diagnostics.push(Diagnostic::new(range, message));
                            return None;
                        }
                    }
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
    pub(super) fn item_visibility(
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

    pub(super) fn collect_module(&mut self, ctx: Ctx, m: ast::Module<'_>) {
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
                super::super::attributes::check_debugger_visualizer(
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

    pub(super) fn module_dir(&self, ctx: Ctx) -> (&FsPath, Option<ModuleDirKind>) {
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

    pub(super) fn collect_module_inner(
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
                attr_name(attr) == Some("macro_use") && super::super::attributes::bare_attr(attr)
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
                attr_name(attr) == Some("macro_use") && super::super::attributes::bare_attr(attr)
            });
            self.collect_file(module, file);
        }
    }

    pub(super) fn collect_use(&mut self, ctx: Ctx, u: ast::Use<'_>) {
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
    pub(super) fn collect_use_tree(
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
                // `use super::super::{super::super::x}` is `use super::super::super::super::x`.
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

    pub(super) fn collect_scoped_import(&mut self, import: Use, scope: Option<MacroScopeId>) {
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

    pub(super) fn collect_pending_macro_imports(&mut self) {
        for (import, scope) in std::mem::take(&mut self.pending_macro_imports) {
            self.collect_scoped_import(import, Some(scope));
        }
    }

    pub(super) fn collect_extern_macros(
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
            // Keep archive order independent of symbol interning order.
            exported.sort_by_key(|(name, _)| name.as_str());
        }
        self.items.crates[krate.0 as usize]
            .macro_use
            .extend(exported);
    }

    /// `extern crate alloc;`: `alloc` may be named by path, as rustc's
    /// `alloc` may once declared. `core` always may.
    pub(super) fn collect_extern_crate(&mut self, ctx: Ctx, e: ast::ExternCrate<'_>) {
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

    pub(super) fn collect_extern_block(&mut self, ctx: Ctx, block: ast::ExternBlock<'_>) {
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
                if let Some(library) = super::super::attributes::link_attr(attr, diagnostics) {
                    let owned = (self.items.modules[ctx.module].krate, library);
                    if !self.items.crate_native_libraries.contains(&owned) {
                        self.items.crate_native_libraries.push(owned);
                    }
                    if !self.items.native_libraries.contains(&library) {
                        self.items.native_libraries.push(library);
                    }
                }
            } else {
                super::super::attributes::check_attr(attr, diagnostics);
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

    pub(super) fn collect_extern_item(&mut self, ctx: Ctx, abi: Abi, item: ast::Item<'_>) {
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
