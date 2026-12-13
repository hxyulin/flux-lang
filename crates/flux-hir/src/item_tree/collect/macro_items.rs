//! Macro definition, expansion, and deferred item-macro collection.

use super::*;

impl Collector<'_> {
    pub(super) fn record_macro_path(&mut self, ctx: Ctx, path: ast::Path<'_>, expected: MacroId) {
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

    /// Expands `call`, a macro call in type position.
    pub(super) fn expand_type_call(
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

    /// Includes keep their own physical file and ranges.
    pub(super) fn add_macro_source(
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
    pub(super) fn define_macro(
        &mut self,
        ctx: Ctx,
        node: SyntaxNode<'_>,
        export: bool,
        builtin: bool,
    ) {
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
    pub(super) fn collect_macro_call(&mut self, ctx: Ctx, mc: ast::MacroCall<'_>) {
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
                    super::super::attributes::collapse_debuginfo_attr(
                        attr,
                        &mut has_collapse_debuginfo,
                        &mut self.items.diagnostics,
                    );
                }
                // Rustc accepts this legacy spelling with an unused-attribute warning.
                Some("macro_use") if is_definition && super::super::attributes::bare_attr(attr) => {
                }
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

    pub(super) fn collect_resolved_macro_call(
        &mut self,
        ctx: Ctx,
        mc: ast::MacroCall<'_>,
        def: MacroId,
    ) {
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
    pub(super) fn collect_pending_items(&mut self, from: super::super::ItemCounts) {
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

    pub(super) fn collect_pending_body_macros(&mut self, from: super::super::ItemCounts) {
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
                self.items
                    .def_map
                    .scopes
                    .resize_with(self.items.modules.len(), Default::default);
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

    pub(super) fn collect_generated_items(&mut self, ctx: Ctx, range: TextRange, source: String) {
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

    pub(super) fn macro_call_site(&self, ctx: Ctx) -> macros::CallSite<'_> {
        macros::CallSite {
            items: self.items,
            krate: self.items.modules[ctx.module].krate,
            module: ctx.module,
            scope: self.macro_scope,
            local: &[],
            real_file: self.items.real_file(ctx.file),
            outermost_call: None,
            read_text: SourceDb::read_include_str,
        }
    }

    pub(super) fn is_derive_attr(&self, ctx: Ctx, attr: ast::Attr<'_>) -> bool {
        attr_name(attr) == Some("derive")
            || self.resolves_builtin_attr(ctx.module, attr, macros::Builtin::Derive)
    }

    pub(super) fn is_test_attr(&self, module: ModuleId, attr: ast::Attr<'_>) -> bool {
        attr_name(attr) == Some("test")
            || self.resolves_builtin_attr(module, attr, macros::Builtin::Test)
    }

    pub(super) fn scoped_item_enabled(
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

    pub(super) fn resolves_builtin_attr(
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
}
