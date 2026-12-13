//! What names mean: each module's scope, built from its items and its
//! `use` imports, and the resolution of paths against them.
//!
//! A scope has two namespaces, as in Rust: types (modules, structs,
//! enums) and values (functions, and the constructors of tuple and unit
//! structs). An enum's variants are in its own scope (`E::A`), in both
//! namespaces but for record variants, in the types namespace only, and
//! can be imported from it (`use E::A;`, `use E::*;`). A
//! name not found in a module's scope is looked up in the prelude
//! (`core::prelude::rust_2024`), then among crates (`core`), then, for
//! types, among the primitive types, so items shadow them all.
//!
//! Imports are resolved together by iterating until nothing changes,
//! since one import can depend on another (`use a::b;` where `a` is
//! itself imported). An import waits while another unresolved one could
//! bind a name in its path. Glob imports bring in every name visible to the
//! importing module, below explicit items and imports; a name two globs
//! disagree on is ambiguous, an error only where it is used.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use flux_intern::{Symbol, kw, sym};
use flux_syntax::TextRange;

use crate::item_tree::{
    AssocItem, ConstId, ImplTarget, ItemCounts, ItemTree, ModuleId, Path, PathAnchor, StructKind,
    TraitId, TypeAliasId, TypeRef, UseKind, Visibility, is_primitive,
};
use crate::{Diagnostic, FileId, FunctionId, MacroId, StructId};

/// A namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ns {
    Types,
    Values,
    /// Macros named by path: `#[macro_export]` ones at their crate's
    /// root, and `use` imports of `macro_rules!` macros.
    Macros,
}

/// An item a name can mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Def {
    Primitive(Symbol),
    Module(ModuleId),
    Struct(StructId),
    Trait(TraitId),
    Function(FunctionId),
    Const(ConstId),
    /// Variant `index` of an enum.
    Variant(StructId, u32),
    /// `type A = T;`, in the types namespace.
    TypeAlias(TypeAliasId),
    /// `static X: T = v;`, in the values namespace.
    Static(ConstId),
    /// A macro, in the macros namespace.
    Macro(MacroId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub def: Def,
    pub vis: Visibility,
    pub kind: BindingKind,
    /// The item or import that made it, for "defined multiple times".
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    /// Defined here.
    Item,
    /// `use a::b;`
    Import,
    /// `use a::*;`
    Glob,
    /// Two globs bring different items under this name.
    AmbiguousGlob,
}

#[derive(Debug, Default, Clone)]
pub struct Scope {
    pub types: FxHashMap<Symbol, Binding>,
    pub values: FxHashMap<Symbol, Binding>,
    pub macros: FxHashMap<Symbol, Binding>,
    /// Traits imported as `_`, including anonymous public glob reexports.
    pub anonymous_traits: Vec<Binding>,
}

impl Scope {
    fn ns(&self, ns: Ns) -> &FxHashMap<Symbol, Binding> {
        match ns {
            Ns::Types => &self.types,
            Ns::Values => &self.values,
            Ns::Macros => &self.macros,
        }
    }

    fn ns_mut(&mut self, ns: Ns) -> &mut FxHashMap<Symbol, Binding> {
        match ns {
            Ns::Types => &mut self.types,
            Ns::Values => &mut self.values,
            Ns::Macros => &mut self.macros,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DefMap {
    /// Each module's scope, by module index. Forks share the resolved scopes.
    pub scopes: Vec<Arc<Scope>>,
    /// `core::prelude::rust_2024`, used by 2024 `core` and `no_std` modules.
    pub prelude: Option<ModuleId>,
    /// `alloc::prelude::rust_2024`, `core`'s and `alloc`'s names (`Vec`,
    /// `String`, `Box`), used as the 2024 `std` prelude.
    pub std_prelude: Option<ModuleId>,
    pub prelude_2021: Option<ModuleId>,
    pub std_prelude_2021: Option<ModuleId>,
    pub prelude_2018: Option<ModuleId>,
    pub std_prelude_2018: Option<ModuleId>,
    /// Names whose import failed, by module: uses of them are not
    /// reported again.
    pub failed_imports: FxHashSet<(ModuleId, Symbol)>,
    /// How many unresolved imports could still bind each `(module, name, ns)`
    /// while imports are being resolved: what the name means otherwise, through
    /// a glob or from outside the module, is not known yet.
    undetermined: FxHashMap<(ModuleId, Symbol, Ns), u32>,
}

impl DefMap {
    pub(crate) fn resize_scopes(&mut self, modules: usize) {
        if modules > self.scopes.len() {
            self.scopes.resize(modules, Arc::default());
        } else {
            self.scopes.truncate(modules);
        }
    }

    fn scope_mut(&mut self, module: ModuleId) -> &mut Scope {
        Arc::make_mut(&mut self.scopes[module.index()])
    }

    /// Whether an unresolved import could bind `name` in `module`'s namespace
    /// `ns` over `binding`, what it means there now.
    fn is_undetermined(
        &self,
        module: ModuleId,
        name: Symbol,
        ns: Ns,
        binding: Option<&Binding>,
    ) -> bool {
        !self.undetermined.is_empty()
            && !binding.is_some_and(|b| matches!(b.kind, BindingKind::Item | BindingKind::Import))
            && self.undetermined.contains_key(&(module, name, ns))
    }
}

/// What a path means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    Def(Def),
    /// A primitive type: `i32`.
    Primitive(Symbol),
    /// An associated function: `S::new`, `i32::abs`.
    Assoc(FunctionId),
    /// An associated constant: `S::X`, `i32::MAX`.
    AssocConst(ConstId),
    /// `Self`, in an `impl` block.
    SelfType,
    /// `S::f` where `S`'s inherent blocks have no `f`: the segments
    /// before this one name a type, and this one an item that type
    /// checking looks for among the traits it implements.
    TypeRelative(usize),
    /// `Tr::f`: function or constant `f` of trait `Tr`, named by the
    /// segment before it.
    TraitItem(TraitId, AssocItem),
}

/// Why a path did not resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// Its last segment names nothing; `module` is where it was looked
    /// for, `None` for a single name looked up in scope. The caller says
    /// what it was looking for: "cannot find function `f` in module `m`".
    NotFound {
        segment: usize,
        module: Option<ModuleId>,
    },
    /// It names something private here; it would mean `resolved`.
    Private {
        segment: usize,
        message: String,
        resolved: Resolved,
    },
    /// Anything else, with rustc's message.
    Failed { at: At, message: String },
    /// A name whose import failed, which was reported there.
    Reported,
}

/// The part of a path an error is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    Segment(usize),
    /// The `n`th `crate`, `self` or `super` before the names.
    Anchor(usize),
    /// The whole path.
    Whole,
}

impl ResolveError {
    /// The range of the part of `path` this is about; `whole` if unknown.
    pub fn range(&self, path: &Path, whole: TextRange) -> TextRange {
        match self {
            ResolveError::NotFound { segment, .. } | ResolveError::Private { segment, .. } => {
                path.range(*segment, whole)
            }
            ResolveError::Failed {
                at: At::Segment(segment),
                ..
            } => path.range(*segment, whole),
            ResolveError::Failed {
                at: At::Anchor(n), ..
            } => path.anchor_ranges.get(*n).copied().unwrap_or(whole),
            ResolveError::Failed { at: At::Whole, .. } => whole,
            ResolveError::Reported => whole,
        }
    }

    /// The segment it is about, the first one for an anchor.
    pub fn segment(&self) -> usize {
        match self {
            ResolveError::NotFound { segment, .. }
            | ResolveError::Private { segment, .. }
            | ResolveError::Failed {
                at: At::Segment(segment),
                ..
            } => *segment,
            ResolveError::Failed { .. } | ResolveError::Reported => 0,
        }
    }
}

impl ItemTree {
    fn unavailable_c_void_variant(&self, from: ModuleId, def: Def) -> bool {
        !self.is_core(from)
            && matches!(def, Def::Variant(id, _)
            if self.is_core(self.structs[id].loc.module)
                && crate::library::is_c_void(id))
    }

    fn variant_resolution(
        &self,
        from: ModuleId,
        strukt: StructId,
        variant: u32,
        segment: usize,
        ns: Ns,
    ) -> Result<Resolved, ResolveError> {
        let resolved = Resolved::Def(Def::Variant(strukt, variant));
        let def = self.structs[strukt].variant(variant);
        if ns == Ns::Values
            && def.kind != StructKind::Record
            && self.externally_non_exhaustive_variant(strukt, variant, from)
        {
            return Err(ResolveError::Private {
                segment,
                message: format!("variant `{}` is private", def.name),
                resolved,
            });
        }
        Ok(resolved)
    }

    /// Resolves `path`, written in `from`, in namespace `ns`.
    pub fn resolve(&self, from: ModuleId, path: &Path, ns: Ns) -> Result<Resolved, ResolveError> {
        self.resolve_with_visibility(from, path, ns, &mut None)
    }

    fn resolve_with_visibility(
        &self,
        from: ModuleId,
        path: &Path,
        ns: Ns,
        visibility: &mut Option<Visibility>,
    ) -> Result<Resolved, ResolveError> {
        let mut private = None;
        let resolved = self.resolve_inner(from, path, ns, &mut private, visibility)?;
        if matches!(resolved, Resolved::Def(def) if self.unavailable_c_void_variant(from, def)) {
            return Err(ResolveError::Failed {
                at: At::Whole,
                message: "`c_void` variants are not supported yet".into(),
            });
        }
        // Rust permits stable item paths through this module. Naming the
        // module itself, including as the target of a glob, is feature-gated.
        if let Resolved::Def(Def::Module(module)) = resolved
            && self.modules[module].name.as_str() == "intrinsics"
            && self.is_std(module)
            && !self.is_std(from)
        {
            return Err(ResolveError::Failed {
                at: At::Segment(path.segments.len().saturating_sub(1)),
                message: "use of unstable library feature `core_intrinsics`".into(),
            });
        }
        match private {
            Some((segment, message)) => Err(ResolveError::Private {
                segment,
                message,
                resolved,
            }),
            None => match resolved {
                Resolved::Def(Def::Variant(strukt, variant)) => self.variant_resolution(
                    from,
                    strukt,
                    variant,
                    path.segments.len().saturating_sub(1),
                    ns,
                ),
                _ => Ok(resolved),
            },
        }
    }

    /// Resolves `path`, recording the first private item on the way in
    /// `private` and carrying on, as rustc does.
    fn resolve_inner(
        &self,
        from: ModuleId,
        path: &Path,
        ns: Ns,
        private: &mut Option<(usize, String)>,
        visibility: &mut Option<Visibility>,
    ) -> Result<Resolved, ResolveError> {
        let fail = |at: At, message: String| ResolveError::Failed { at, message };
        let segments = &path.segments;
        let (mut module, start) = match path.anchor {
            PathAnchor::Crate => (self.module_of(self.modules[from].krate), 0),
            PathAnchor::DefinitionCrate(id) => (self.module_of(id), 0),
            PathAnchor::SelfModule => (self.named_module(from), 0),
            PathAnchor::Super(n) => {
                let mut module = self.named_module(from);
                for k in 0..n {
                    match self.modules[module].parent {
                        Some(parent) => module = self.named_module(parent),
                        None => {
                            let message = format!(
                                "too many leading `super` keywords within `{}`",
                                self.module_path(from)
                            );
                            return Err(fail(At::Anchor(k as usize), message));
                        }
                    }
                }
                (module, 0)
            }
            PathAnchor::Global => {
                if path.edition.unwrap_or_else(|| self.edition(from)) == flux_syntax::Edition::E2015
                {
                    let root = self.module_of(self.modules[from].krate);
                    let first = segments.first().copied();
                    let own = &self.crates[self.modules[from].krate.0 as usize];
                    // A macro can bring a 2015 path into a newer crate. The
                    // path still starts at the root, whose extern prelude
                    // comes from the crate where the macro is used.
                    let implicit = first.filter(|&name| {
                        self.edition(from) != flux_syntax::Edition::E2015
                            || name == sym::std && !own.no_std
                            || name == sym::core && own.no_std
                    });
                    if let Some(name) = implicit
                        && self.scope_binding(root, name, Ns::Types).is_none()
                        && !self.import_may_bind(root, name, Ns::Types)
                        && let Some(module) = self.loaded_extern_crate(name, from)
                    {
                        (module, 1)
                    } else {
                        (root, 0)
                    }
                } else {
                    let Some(&first) = segments.first() else {
                        return Err(fail(At::Segment(0), "expected a name after `::`".into()));
                    };
                    // `$crate` of `alloc`'s macros is `::alloc`, which the
                    // program may not have declared.
                    match self
                        .loaded_extern_crate(first, from)
                        .or_else(|| self.any_crate(first, from))
                    {
                        Some(root) => (root, 1),
                        None => {
                            let what = if segments.len() == 1 { "crate " } else { "" };
                            return Err(fail(
                                At::Segment(0),
                                format!(
                                    "cannot find {what}`{first}` in the list of imported crates"
                                ),
                            ));
                        }
                    }
                }
            }
            PathAnchor::Plain => {
                let Some(&first) = segments.first() else {
                    return Err(fail(At::Segment(0), "expected a path".into()));
                };
                let first_ns = if segments.len() == 1 { ns } else { Ns::Types };
                if self.import_may_bind(from, first, first_ns) {
                    return Err(ResolveError::NotFound {
                        segment: 0,
                        module: None,
                    });
                }
                if let Some(binding) = self.scope_binding(from, first, first_ns)
                    && binding.kind == BindingKind::AmbiguousGlob
                {
                    return Err(fail(At::Segment(0), format!("`{first}` is ambiguous")));
                }
                // A failed import's name shadows the prelude's, as rustc's
                // dummy binding does.
                if self.failed_import(from, first)
                    && self.scope_binding(from, first, first_ns).is_none()
                {
                    return Err(ResolveError::Reported);
                }
                if segments.len() == 1 {
                    let resolved = self.lookup(from, first, ns).ok_or(ResolveError::NotFound {
                        segment: 0,
                        module: None,
                    })?;
                    if let Some(binding) = self.scope_binding(from, first, ns)
                        && resolved == Resolved::Def(binding.def)
                    {
                        *visibility = Some(binding.vis);
                    }
                    return Ok(resolved);
                }
                match self.lookup(from, first, Ns::Types) {
                    Some(Resolved::Def(Def::Module(module))) => (module, 1),
                    Some(Resolved::Def(Def::Struct(strukt))) => {
                        return self.resolve_assoc(from, ImplTarget::Struct(strukt), path, 1, ns);
                    }
                    Some(Resolved::Primitive(name)) => {
                        return self.resolve_assoc(from, ImplTarget::Primitive(name), path, 1, ns);
                    }
                    Some(Resolved::Def(Def::Trait(t))) => {
                        return self.resolve_trait_item(t, path, 1, ns);
                    }
                    Some(Resolved::Def(Def::TypeAlias(a))) => {
                        return self.resolve_alias_item(from, a, path, 1, ns);
                    }
                    Some(Resolved::SelfType) => return Ok(Resolved::SelfType),
                    _ => {
                        let message = if first == sym::alloc {
                            "use of unresolved module or unlinked crate `alloc`".to_owned()
                        } else {
                            format!("cannot find module or crate `{first}` in this scope")
                        };
                        return Err(fail(At::Segment(0), message));
                    }
                }
            }
        };
        if start == segments.len() {
            // `crate`, `self` or `super` alone: a module.
            return Ok(Resolved::Def(Def::Module(module)));
        }
        for i in start..segments.len() {
            let name = segments[i];
            let last = i + 1 == segments.len();
            let ns_here = if last { ns } else { Ns::Types };
            let binding = self.def_map.scopes[module.index()].ns(ns_here).get(&name);
            if self.def_map.is_undetermined(module, name, ns_here, binding) {
                return Err(ResolveError::NotFound {
                    segment: i,
                    module: Some(module),
                });
            }
            let Some(binding) = binding.copied() else {
                // flux's `core` is a small part of Rust's.
                if self.is_core(module) && !self.is_core(from) {
                    let shown: Vec<String> = segments[..=i].iter().map(|s| s.to_string()).collect();
                    let message = format!("`{}` is not supported yet", shown.join("::"));
                    return Err(fail(At::Segment(i), message));
                }
                if last {
                    return Err(ResolveError::NotFound {
                        segment: i,
                        module: Some(module),
                    });
                }
                let message = format!("cannot find `{name}` in {}", self.module_desc(module));
                return Err(fail(At::Segment(i), message));
            };
            // Printing macros live in Flux's core for its shared runtime,
            // but the public Rust API exports them through std, not core.
            let target = &self.crates[self.modules[module].krate.0 as usize];
            let source = &self.crates[self.modules[from].krate.0 as usize];
            if ns_here == Ns::Macros
                && target.is_core
                && target.name == sym::core
                && (crate::macros::CORE_STD_MACROS.contains(&name.as_str())
                    || (module == target.root
                        && matches!(binding.def, Def::Macro(id) if matches!(
                            self.macros[id].kind,
                            crate::MacroKind::Builtin(crate::Builtin::Asm | crate::Builtin::NakedAsm)
                        ))))
                && !source.is_core
                && self.modules[source.root].file != crate::FileId::std_root()
            {
                return Err(ResolveError::NotFound {
                    segment: i,
                    module: Some(module),
                });
            }
            if binding.kind == BindingKind::AmbiguousGlob {
                return Err(fail(At::Segment(i), format!("`{name}` is ambiguous")));
            }
            if private.is_none() && !self.is_visible(binding.vis, from) {
                *private = Some((i, self.private_message(binding, name, ns_here)));
            }
            if last {
                *visibility = Some(binding.vis);
            }
            match binding.def {
                Def::Module(m) if !last => module = m,
                Def::Struct(strukt) if !last => {
                    if i + 2 != segments.len() {
                        return Err(fail(At::Segment(0), "ambiguous associated type".into()));
                    }
                    return self.resolve_assoc(from, ImplTarget::Struct(strukt), path, i + 1, ns);
                }
                Def::Trait(t) if !last => return self.resolve_trait_item(t, path, i + 1, ns),
                Def::TypeAlias(a) if !last => {
                    return self.resolve_alias_item(from, a, path, i + 1, ns);
                }
                Def::Primitive(name) if !last => {
                    return self.resolve_assoc(from, ImplTarget::Primitive(name), path, i + 1, ns);
                }
                Def::Primitive(name) => return Ok(Resolved::Primitive(name)),
                def if last => return Ok(Resolved::Def(def)),
                _ => {
                    let message = format!("expected module, found `{name}`");
                    return Err(fail(At::Segment(i), message));
                }
            }
        }
        unreachable!("the loop returns at the last segment")
    }

    /// "function `f` is private", as rustc says it.
    fn private_message(&self, binding: Binding, name: Symbol, ns: Ns) -> String {
        let what = match binding.def {
            Def::Primitive(_) => "builtin type",
            Def::Module(_) => "module",
            Def::Struct(s) if self.structs[s].is_enum() => "enum",
            Def::Struct(s) if ns == Ns::Values && self.structs[s].kind == StructKind::Unit => {
                "unit struct"
            }
            Def::Struct(_) => "struct",
            Def::Trait(_) => "trait",
            Def::Function(_) => "function",
            Def::Const(_) => "constant",
            Def::Static(_) => "static",
            Def::Variant(..) => "variant",
            Def::TypeAlias(_) => "type alias",
            Def::Macro(_) => "macro",
        };
        let import = if binding.kind == BindingKind::Item {
            ""
        } else {
            " import"
        };
        format!("{what}{import} `{name}` is private")
    }

    /// `T::name`, where segment `index` is `name`.
    pub fn resolve_assoc(
        &self,
        from: ModuleId,
        target: ImplTarget,
        path: &Path,
        index: usize,
        ns: Ns,
    ) -> Result<Resolved, ResolveError> {
        let name = path.segments[index];
        if index + 1 != path.segments.len() {
            return Err(ResolveError::Failed {
                at: At::Segment(0),
                message: "ambiguous associated type".into(),
            });
        }
        // An enum's variants come before its associated items.
        if let ImplTarget::Struct(strukt) = target
            && let Some(variant) = self.structs[strukt].variant_named(name)
        {
            if self.unavailable_c_void_variant(from, Def::Variant(strukt, variant)) {
                return Err(ResolveError::Failed {
                    at: At::Whole,
                    message: "`c_void` variants are not supported yet".into(),
                });
            }
            // A record variant is a type only.
            if ns == Ns::Values && self.structs[strukt].variant(variant).kind == StructKind::Record
            {
                return Err(ResolveError::NotFound {
                    segment: index,
                    module: None,
                });
            }
            return self.variant_resolution(from, strukt, variant, index, ns);
        }
        // `S::Out` needs `<S as Tr>::Out`.
        if ns != Ns::Values {
            return Err(ResolveError::Failed {
                at: At::Whole,
                message: "ambiguous associated type".into(),
            });
        }
        // Specialized inherent blocks are selected for the instantiated Self,
        // including visibility and trait fallback, during type checking.
        if matches!(target, ImplTarget::Struct(s) if !self.structs[s].generics.is_empty()) {
            return Ok(Resolved::TypeRelative(index));
        }
        let Some(item) = self.assoc_item(target, name) else {
            // Perhaps a trait's, which type checking finds.
            return Ok(Resolved::TypeRelative(index));
        };
        let (vis, resolved) = match item {
            AssocItem::Function(f) => {
                let data = &self.functions[f];
                // A no_std crate can use a trait method with the name of a
                // primitive std method. Type checking knows whether std has
                // actually been loaded by the caller.
                if matches!(target, ImplTarget::Primitive(_)) && self.is_std(data.loc.module) {
                    return Ok(Resolved::TypeRelative(index));
                }
                (data.loc.vis, Resolved::Assoc(f))
            }
            AssocItem::Const(c) => (self.consts[c].loc.vis, Resolved::AssocConst(c)),
        };
        if !self.is_visible(vis, from) {
            // A private inherent item does not hide an accessible trait item.
            // Type checking resolves that choice for the actual Self.
            return Ok(Resolved::TypeRelative(index));
        }
        Ok(resolved)
    }

    /// `A::name`, where segment `index` is `name` and `A` is a type
    /// alias: a variant of the enum it names, or an item type checking
    /// finds on the type it names (`TypeRelative`), with its arguments.
    fn resolve_alias_item(
        &self,
        from: ModuleId,
        alias: TypeAliasId,
        path: &Path,
        index: usize,
        ns: Ns,
    ) -> Result<Resolved, ResolveError> {
        if index + 1 != path.segments.len() {
            return Err(ResolveError::Failed {
                at: At::Segment(0),
                message: "ambiguous associated type".into(),
            });
        }
        let name = path.segments[index];
        if let Some(ImplTarget::Struct(strukt)) = self.alias_target(alias)
            && let Some(variant) = self.structs[strukt].variant_named(name)
        {
            if self.unavailable_c_void_variant(
                self.type_aliases[alias].loc.module,
                Def::Variant(strukt, variant),
            ) {
                return Err(ResolveError::Failed {
                    at: At::Whole,
                    message: "`c_void` variants are not supported yet".into(),
                });
            }
            if ns == Ns::Values && self.structs[strukt].variant(variant).kind == StructKind::Record
            {
                return Err(ResolveError::NotFound {
                    segment: index,
                    module: None,
                });
            }
            return self.variant_resolution(from, strukt, variant, index, ns);
        }
        if ns != Ns::Values {
            return Err(ResolveError::Failed {
                at: At::Whole,
                message: "ambiguous associated type".into(),
            });
        }
        Ok(Resolved::TypeRelative(index))
    }

    /// The struct, enum or primitive type alias `alias` names, through
    /// other aliases, if it names one by a path: what `impl` blocks for
    /// it, its variants and struct expressions through it are of.
    pub fn alias_target(&self, alias: TypeAliasId) -> Option<ImplTarget> {
        let mut alias = alias;
        // A cycle of aliases is reported where they are checked.
        for _ in 0..64 {
            let data = &self.type_aliases[alias];
            let TypeRef::Path(path) = &data.ty else {
                return None;
            };
            match self.resolve(data.loc.module, path, Ns::Types) {
                Ok(Resolved::Def(Def::Struct(s)))
                | Err(ResolveError::Private {
                    resolved: Resolved::Def(Def::Struct(s)),
                    ..
                }) => return Some(ImplTarget::Struct(s)),
                Ok(Resolved::Primitive(p)) => return Some(ImplTarget::Primitive(p)),
                Ok(Resolved::Def(Def::TypeAlias(next)))
                | Err(ResolveError::Private {
                    resolved: Resolved::Def(Def::TypeAlias(next)),
                    ..
                }) => alias = next,
                _ => return None,
            }
        }
        None
    }

    /// `Tr::name`, where segment `index` is `name`.
    fn resolve_trait_item(
        &self,
        t: TraitId,
        path: &Path,
        index: usize,
        ns: Ns,
    ) -> Result<Resolved, ResolveError> {
        let name = path.segments[index];
        if index + 1 != path.segments.len() || ns != Ns::Values {
            return Err(ResolveError::Failed {
                at: At::Whole,
                message: "ambiguous associated type".into(),
            });
        }
        let data = &self.traits[t];
        match data.value(self, name) {
            Some(item) => Ok(Resolved::TraitItem(t, item)),
            None => Err(ResolveError::Failed {
                at: At::Segment(index),
                message: format!(
                    "cannot find method or associated constant `{name}` in trait `{}`",
                    data.name
                ),
            }),
        }
    }

    /// The binding of `name` in the scope of `module`, or for a block, of
    /// the innermost module around it with one.
    pub(crate) fn scope_binding(&self, module: ModuleId, name: Symbol, ns: Ns) -> Option<Binding> {
        let mut module = module;
        loop {
            if let Some(&binding) = self.def_map.scopes[module.index()].ns(ns).get(&name) {
                return Some(binding);
            }
            let data = &self.modules[module];
            match (data.block, data.parent) {
                (Some(_), Some(parent)) => module = parent,
                _ => return None,
            }
        }
    }

    /// Whether an unresolved import could still change what `name` means
    /// in the scope of `module`.
    fn import_may_bind(&self, module: ModuleId, name: Symbol, ns: Ns) -> bool {
        let mut module = module;
        while !self.def_map.undetermined.is_empty() {
            let binding = self.def_map.scopes[module.index()].ns(ns).get(&name);
            if self.def_map.is_undetermined(module, name, ns, binding) {
                return true;
            }
            let data = &self.modules[module];
            match (binding, data.block, data.parent) {
                (None, Some(_), Some(parent)) => module = parent,
                _ => return false,
            }
        }
        false
    }

    /// Whether importing `name` failed in `module` or a module around
    /// it that `module`'s names are looked up in.
    fn failed_import(&self, module: ModuleId, name: Symbol) -> bool {
        let mut module = module;
        loop {
            if self.def_map.failed_imports.contains(&(module, name)) {
                return true;
            }
            let data = &self.modules[module];
            match (data.block, data.parent) {
                (Some(_), Some(parent)) => module = parent,
                _ => return false,
            }
        }
    }

    /// A single name, in scope in `module`: a block's items, then those
    /// of the blocks and module around it.
    pub fn lookup(&self, module: ModuleId, name: Symbol, ns: Ns) -> Option<Resolved> {
        if name == kw::SelfUpper && ns == Ns::Types {
            return Some(Resolved::SelfType);
        }
        if let Some(binding) = self.scope_binding(module, name, ns)
            && binding.kind != BindingKind::AmbiguousGlob
            && !self.unavailable_c_void_variant(module, binding.def)
        {
            return Some(match binding.def {
                Def::Primitive(name) => Resolved::Primitive(name),
                def => Resolved::Def(def),
            });
        }
        let own = &self.crates[self.modules[module].krate.0 as usize];
        let prelude = self.prelude_for(module);
        if let Some(prelude) = prelude
            && let Some(binding) = self.def_map.scopes[prelude.index()].ns(ns).get(&name)
            && binding.vis == Visibility::Public
        {
            return Some(match binding.def {
                Def::Primitive(name) => Resolved::Primitive(name),
                def => Resolved::Def(def),
            });
        }
        if ns == Ns::Macros
            && let Some(&(_, id)) = own.macro_use.iter().rev().find(|&&(n, _)| n == name)
        {
            return Some(Resolved::Def(Def::Macro(id)));
        }
        if ns == Ns::Macros
            && let Some(&id) = self.macro_prelude.get(&name)
        {
            let source = &self.crates[self.macros[id].krate.0 as usize];
            if !own.no_std
                || (source.name == sym::core
                    && !crate::macros::CORE_STD_MACROS.contains(&name.as_str()))
            {
                return Some(Resolved::Def(Def::Macro(id)));
            }
        }
        if ns == Ns::Types {
            if let Some(root) = self.loaded_extern_crate(name, module) {
                return Some(Resolved::Def(Def::Module(root)));
            }
            if is_primitive(name) {
                return Some(Resolved::Primitive(name));
            }
        }
        None
    }

    /// The prelude is selected by the consuming crate's edition.
    pub fn prelude_for(&self, module: ModuleId) -> Option<ModuleId> {
        let own = &self.crates[self.modules[module].krate.0 as usize];
        use flux_syntax::Edition;
        let (core, std) = match own.edition {
            Edition::E2015 | Edition::E2018 => {
                (self.def_map.prelude_2018, self.def_map.std_prelude_2018)
            }
            Edition::E2021 => (self.def_map.prelude_2021, self.def_map.std_prelude_2021),
            Edition::E2024 => (self.def_map.prelude, self.def_map.std_prelude),
        };
        if own.is_core || own.no_std {
            core
        } else {
            std.or(core)
        }
    }

    /// A committed external path loads metadata, independently of its spelling
    /// or whether it introduces a name into the current module.
    pub(crate) fn loaded_extern_crate(&self, name: Symbol, module: ModuleId) -> Option<ModuleId> {
        let root = self.extern_crate(name, module)?;
        self.load_extern(self.modules[module].krate, self.modules[root].krate);
        Some(root)
    }

    /// The root of the crate called `name`, as seen from `module`: `core`,
    /// `std`, and `alloc` from later crates once `extern crate alloc;`
    /// declares it (or from `core`-like ones). A crate sees only those
    /// before it.
    pub(crate) fn extern_crate(&self, name: Symbol, module: ModuleId) -> Option<ModuleId> {
        let own = self.modules[module].krate;
        let own_data = &self.crates[own.0 as usize];
        if let Some((_, target)) = own_data
            .extern_aliases
            .iter()
            .find(|(alias, _)| *alias == name)
        {
            return Some(self.module_of(*target));
        }
        if let Some((_, target)) = own_data
            .dependencies
            .iter()
            .find(|(alias, _)| *alias == name)
        {
            return Some(self.module_of(*target));
        }
        self.crates
            .iter()
            .enumerate()
            .find(|(i, c)| {
                c.name == name
                    && (c.is_core || c.name == sym::std || c.name.as_str() == "proc_macro")
                    && (*i as u32) < own.0
            })
            .filter(|_| {
                name == sym::core
                    || (name == sym::std && !own_data.no_std)
                    || own_data.is_core
                    || own_data.externs.contains(&name)
            })
            .map(|(_, c)| c.root)
    }

    /// The root of the embedded crate `name` before `module`'s,
    /// declared or not.
    fn any_crate(&self, name: Symbol, module: ModuleId) -> Option<ModuleId> {
        let own = self.modules[module].krate;
        let own_data = &self.crates[own.0 as usize];
        if own_data.no_std && name != sym::core && !own_data.externs.contains(&name) {
            return None;
        }
        self.crates
            .iter()
            .enumerate()
            .find(|(i, c)| {
                c.name == name
                    && (c.is_core || c.name == sym::std || c.name.as_str() == "proc_macro")
                    && (*i as u32) < own.0
            })
            .map(|(_, c)| c.root)
    }

    /// `crate::a::b`, as rustc names modules.
    pub fn module_path(&self, module: ModuleId) -> String {
        let module = self.named_module(module);
        let m = &self.modules[module];
        match m.parent {
            Some(parent) => format!("{}::{}", self.module_path(parent), m.name),
            None if m.krate != self.main_crate() => m.name.to_string(),
            None => "crate".to_owned(),
        }
    }

    /// "the crate root", "crate `core`" or "module `m`", for messages
    /// about names not found there.
    pub fn in_module(&self, module: ModuleId) -> String {
        let m = &self.modules[module];
        match m.parent {
            None if m.krate == self.main_crate() => "the crate root".to_owned(),
            None => format!("crate `{}`", m.name),
            Some(_) => format!("module `{}`", m.name),
        }
    }

    /// "the crate root", "`core`" or "`m`", for messages.
    pub fn module_desc(&self, module: ModuleId) -> String {
        let m = &self.modules[module];
        match m.parent {
            None if m.krate == self.main_crate() => "the crate root".to_owned(),
            _ => format!("`{}`", m.name),
        }
    }

    /// The visibility of `def` itself.
    fn def_vis(&self, def: Def) -> Visibility {
        match def {
            Def::Primitive(_) => Visibility::Public,
            Def::Module(m) => self.modules[m].vis,
            Def::Struct(s) => self.structs[s].loc.vis,
            Def::Trait(t) => self.traits[t].loc.vis,
            Def::Function(f) => self.functions[f].loc.vis,
            Def::Const(c) | Def::Static(c) => self.consts[c].loc.vis,
            Def::Variant(s, _) => self.structs[s].loc.vis,
            Def::TypeAlias(a) => self.type_aliases[a].loc.vis,
            Def::Macro(m) => {
                let krate = self.macros[m].krate;
                if self.exported_macros.get(&(krate, self.macros[m].name)) == Some(&m) {
                    Visibility::Public
                } else {
                    Visibility::Crate(krate)
                }
            }
        }
    }

    /// What `def` is called in messages: "struct", "enum", "variant", ...
    pub fn def_kind(&self, def: Def) -> &'static str {
        match def {
            Def::Primitive(_) => "builtin type",
            Def::Module(_) => "module",
            Def::Struct(s) if self.structs[s].is_enum() => "enum",
            Def::Struct(_) => "struct",
            Def::Trait(_) => "trait",
            Def::Function(_) => "function",
            Def::Const(_) => "constant",
            Def::Static(_) => "static",
            Def::TypeAlias(_) => "type alias",
            Def::Macro(_) => "macro",
            Def::Variant(s, v) => match self.structs[s].variant(v).kind {
                StructKind::Record => "struct variant",
                StructKind::Tuple => "tuple variant",
                StructKind::Unit => "unit variant",
            },
        }
    }
}

/// Resolves the item/import namespaces independently of impl registration.
/// Body macros may need this view before all generated block items exist.
pub(crate) fn resolve_namespaces(items: &mut ItemTree, from: ItemCounts) {
    items.def_map.resize_scopes(items.modules.len());
    define_items(items, from);
    items.def_map.prelude = find_prelude(items, sym::core, "rust_2024");
    items.def_map.std_prelude = find_prelude(items, sym::alloc, "rust_2024");
    items.def_map.prelude_2021 = find_prelude(items, sym::core, "rust_2021");
    items.def_map.std_prelude_2021 = find_prelude(items, sym::alloc, "rust_2021");
    items.def_map.prelude_2018 = find_prelude(items, sym::core, "rust_2018");
    items.def_map.std_prelude_2018 = find_prelude(items, sym::alloc, "rust_2018");
    resolve_imports(items, from.uses as usize);
}

/// Builds namespaces and impl tables for the new crate. Earlier crates
/// are already resolved and cannot see these new items.
pub(crate) fn resolve(items: &mut ItemTree, from: ItemCounts) {
    resolve_namespaces(items, from);
    resolve_impls(items, from.impls as usize);
    // An import into both namespaces reports its problems once. Large
    // crates have hundreds of thousands of diagnostics: compare their
    // messages in place rather than copying each.
    let keep: Vec<bool> = {
        let mut seen = FxHashSet::default();
        (items.diagnostics.iter())
            .map(|d| seen.insert((d.file, d.range, d.message.as_str())))
            .collect()
    };
    let mut keep = keep.into_iter();
    items.diagnostics.retain(|_| keep.next() == Some(true));
}

fn define(items: &mut ItemTree, module: ModuleId, name: Symbol, ns: Ns, binding: Binding) -> bool {
    let scope = items.def_map.scope_mut(module).ns_mut(ns);
    match scope.get(&name) {
        Some(existing)
            if existing.kind == BindingKind::Item || existing.kind == BindingKind::Import =>
        {
            false
        }
        _ => {
            scope.insert(name, binding);
            true
        }
    }
}

/// Puts each item from `from` on in its module's scope, reporting names
/// defined twice.
pub(crate) fn define_items(items: &mut ItemTree, from: ItemCounts) {
    // Module, name, namespaces and binding of each item.
    let mut defined: Vec<(ModuleId, Symbol, &[Ns], Binding)> = Vec::new();
    let item = |def, vis, file, range| Binding {
        def,
        vis,
        kind: BindingKind::Item,
        file,
        range,
    };
    for (id, m) in items.modules.iter().skip(from.modules as usize) {
        // A block's module has no name.
        if let Some(parent) = m.parent.filter(|_| m.block.is_none()) {
            let file = items.modules[parent].file;
            let file = if m.def_range.is_empty() { m.file } else { file };
            let binding = item(Def::Module(id), m.vis, file, m.def_range);
            defined.push((parent, m.name, &[Ns::Types], binding));
        }
    }
    for (id, s) in items.structs.iter().skip(from.structs as usize) {
        let ns: &[Ns] = if s.kind == StructKind::Record {
            &[Ns::Types]
        } else {
            &[Ns::Types, Ns::Values]
        };
        let binding = item(Def::Struct(id), s.loc.vis, s.loc.file, s.def_range);
        if s.non_exhaustive && s.kind != StructKind::Record {
            defined.push((s.loc.module, s.name, &[Ns::Types], binding));
            let mut ctor = binding;
            ctor.vis = non_exhaustive_ctor_vis(items, Ns::Values, binding.def, binding.vis);
            defined.push((s.loc.module, s.name, &[Ns::Values], ctor));
        } else {
            defined.push((s.loc.module, s.name, ns, binding));
        }
    }
    for (id, t) in items.traits.iter().skip(from.traits as usize) {
        let binding = item(Def::Trait(id), t.loc.vis, t.loc.file, t.def_range);
        defined.push((t.loc.module, t.name, &[Ns::Types], binding));
    }
    for (id, a) in items.type_aliases.iter().skip(from.type_aliases as usize) {
        let binding = item(Def::TypeAlias(id), a.loc.vis, a.loc.file, a.def_range);
        defined.push((a.loc.module, a.name, &[Ns::Types], binding));
    }
    for (id, c) in items.consts.iter().skip(from.consts as usize) {
        if let (None, Some(name)) = (c.owner, c.name) {
            let def = match c.is_static {
                Some(_) => Def::Static(id),
                None => Def::Const(id),
            };
            let binding = item(def, c.loc.vis, c.loc.file, c.def_range);
            defined.push((c.loc.module, name, &[Ns::Values], binding));
        }
    }
    for (id, f) in items.functions.iter().skip(from.functions as usize) {
        // Constructors are named through their structs.
        if f.owner.is_none() && f.ctor.is_none() {
            let binding = item(Def::Function(id), f.loc.vis, f.loc.file, f.def_range);
            defined.push((f.loc.module, f.name, &[Ns::Values], binding));
        }
    }
    // `#[macro_export]` macros are at their crate's root, and `use m;`
    // of a `macro_rules!` macro where its import is.
    if let Some((_, first)) = items.modules.iter().nth(from.modules as usize) {
        let krate = first.krate;
        let root = items.module_of(krate);
        for (&(k, name), &id) in &items.exported_macros {
            if k == krate {
                let m = &items.macros[id];
                let binding = item(Def::Macro(id), Visibility::Public, m.file, m.name_range);
                defined.push((root, name, &[Ns::Macros], binding));
            }
        }
    }
    for import in std::mem::take(&mut items.macro_imports) {
        let binding = Binding {
            def: Def::Macro(import.def),
            vis: import.vis,
            kind: BindingKind::Import,
            file: import.file,
            range: import.range,
        };
        defined.push((import.module, import.name, &[Ns::Macros], binding));
    }
    defined.sort_by_key(|(.., b)| (b.file, b.range.start()));
    for (module, name, namespaces, binding) in defined {
        let mut ok = true;
        for &ns in namespaces {
            ok &= define(items, module, name, ns, binding);
        }
        if !ok {
            let message = format!("the name `{name}` is defined multiple times");
            error(items, binding.file, binding.range, message);
        }
    }
}

/// `prelude::rust_2024` of `core`-like crate `krate`.
fn find_prelude(items: &ItemTree, krate: Symbol, edition: &str) -> Option<ModuleId> {
    let core = items
        .crates
        .iter()
        .find(|c| c.is_core && c.name == krate)?
        .root;
    let child = |module: ModuleId, name: Symbol| match items.def_map.scopes[module.index()]
        .types
        .get(&name)?
        .def
    {
        Def::Module(m) => Some(m),
        _ => None,
    };
    child(
        child(core, Symbol::intern("prelude"))?,
        Symbol::intern(edition),
    )
}

/// Resolves every `use` from `from` on, repeating until no import makes
/// progress.
fn resolve_imports(items: &mut ItemTree, from: usize) {
    const ALL_NS: [Ns; 3] = [Ns::Types, Ns::Values, Ns::Macros];

    // Modern imports probe the extern prelude as well as lexical modules.
    // Rust loads that metadata even when a same-named local module wins;
    // explicit `self::`/`crate::` imports and 2015 imports do not probe it.
    for u in items.uses.iter_from(from) {
        if items.edition(u.module) != flux_syntax::Edition::E2015
            && u.path.anchor == PathAnchor::Plain
            && let Some(&name) = u.path.segments.first()
        {
            let _ = items.loaded_extern_crate(name, u.module);
        }
    }

    let mut pending: Vec<(usize, u8, u8)> = (from..items.uses.len())
        .filter(|&i| items.uses[i].kind != UseKind::Glob)
        .map(|i| {
            let mask = if matches!(
                items.uses[i].kind,
                UseKind::Module(_) | UseKind::Anonymous { module_only: true }
            ) {
                0b001
            } else {
                0b111
            };
            (i, mask, mask)
        })
        .collect();
    let mut globs: Vec<_> = (from..items.uses.len())
        .filter(|&i| items.uses[i].kind == UseKind::Glob)
        .map(|i| (i, None))
        .collect();
    // An import can expose more names in a source or destination scope.
    // Within this resolution, every scope mutation goes through a named
    // import or a glob, so stable revisions let a glob skip its binding scan.
    let mut revisions = if globs.is_empty() {
        Vec::new()
    } else {
        vec![0usize; items.modules.len()]
    };
    let mut private_imports = FxHashMap::default();
    let mut reexports = vec![(false, None); items.uses.len() - from];
    for u in items.uses.iter_from(from) {
        match u.kind {
            UseKind::Named(name) => {
                for ns in ALL_NS {
                    *items
                        .def_map
                        .undetermined
                        .entry((u.module, name, ns))
                        .or_default() += 1;
                }
            }
            UseKind::Module(name) => {
                *items
                    .def_map
                    .undetermined
                    .entry((u.module, name, Ns::Types))
                    .or_default() += 1;
            }
            _ => {}
        }
    }
    loop {
        let mut progress = false;
        let mut still = Vec::new();
        for &(i, mut remaining, initial) in &pending {
            // An import does not shadow the names of its own path.
            let binds = match items.uses[i].kind {
                UseKind::Named(name) | UseKind::Module(name) => Some((items.uses[i].module, name)),
                _ => None,
            };
            let mut held_mask = 0u8;
            if let Some((module, name)) = binds {
                for (bit, ns) in ALL_NS.into_iter().enumerate() {
                    if remaining & (1 << bit) != 0
                        && release_import(&mut items.def_map.undetermined, (module, name, ns))
                    {
                        held_mask |= 1 << bit;
                    }
                }
            }
            let u = &items.uses[i];
            let module_only = matches!(
                u.kind,
                UseKind::Module(_) | UseKind::Anonymous { module_only: true }
            );
            let mut found = [None; 3];
            for (bit, ns) in ALL_NS.into_iter().enumerate() {
                if remaining & (1 << bit) == 0 {
                    continue;
                }
                // `extern crate` and `use path::{self}` bind only a type
                // name. A macro with that same name can be imported separately.
                if module_only && ns != Ns::Types {
                    continue;
                }
                let mut visibility = None;
                let def =
                    match items.resolve_with_visibility(u.module, &u.path, ns, &mut visibility) {
                        Ok(Resolved::Def(def)) => def,
                        Ok(Resolved::Primitive(name)) if ns == Ns::Types => Def::Primitive(name),
                        Err(ResolveError::Private {
                            resolved: Resolved::Def(def),
                            segment,
                            message,
                        }) => {
                            // Import the public type without importing its crate-private constructor.
                            if ns == Ns::Values
                                && let Def::Struct(s) = def
                                && items.externally_non_exhaustive(s, u.module)
                            {
                                continue;
                            }
                            private_imports.entry(i).or_insert((segment, message));
                            continue;
                        }
                        _ => continue,
                    };
                if ns == Ns::Values && !constructor_importable(items, def, u.module) {
                    continue;
                }
                // `{self}` imports a module, or an enum.
                let module_like = match def {
                    Def::Module(_) => true,
                    Def::Struct(e) => items.structs[e].is_enum(),
                    _ => false,
                };
                let anonymous_self = matches!(u.kind, UseKind::Anonymous { module_only: true });
                if !module_only || module_like || (anonymous_self && ns == Ns::Types) {
                    found[bit] = Some((ns, def, visibility.unwrap_or_else(|| items.def_vis(def))));
                    remaining &= !(1 << bit);
                }
            }
            let resolved_any = found.iter().any(Option::is_some);
            // Imports rooted directly in an already-finished dependency crate
            // cannot gain new namespaces in later passes of this crate.
            if resolved_any && remaining != 0 && import_from_finished_crate(items, u) {
                remaining = 0;
            }
            if let Some((module, name)) = binds {
                let restore = remaining & held_mask;
                for (bit, ns) in ALL_NS.into_iter().enumerate() {
                    if restore & (1 << bit) != 0 {
                        *items
                            .def_map
                            .undetermined
                            .entry((module, name, ns))
                            .or_default() += 1;
                    }
                }
            }
            if !resolved_any {
                still.push((i, remaining, initial));
                continue;
            }
            progress = true;
            if let Some(revision) = revisions.get_mut(u.module.index()) {
                *revision += 1;
            }
            for (ns, def, visibility) in found.into_iter().flatten() {
                let requested = items.uses[i].vis;
                let vis = restrict_reexport(items, requested, visibility);
                let (has_visible_namespace, restricted) = &mut reexports[i - from];
                if vis == requested {
                    *has_visible_namespace = true;
                } else {
                    restricted.get_or_insert(visibility);
                }
                bind_import(items, i, ns, def, vis);
            }
            // Finding a module does not finish an import's value or macro
            // namespace: a later reexport may provide either binding.
            if remaining != 0 {
                still.push((i, remaining, initial));
            }
        }
        pending = still;
        for (index, previous) in &mut globs {
            let u = &items.uses[*index];
            let module = u.module.index();
            let source = match items.resolve(u.module, &u.path, Ns::Types) {
                Ok(Resolved::Def(Def::Module(source))) => GlobSource::Module(source),
                Ok(Resolved::Def(Def::Struct(e))) if items.structs[e].is_enum() => {
                    GlobSource::Enum(e)
                }
                _ => continue,
            };
            let source_revision = match source {
                GlobSource::Module(source) => revisions[source.index()],
                GlobSource::Enum(_) => 0,
            };
            let state = (source, source_revision, revisions[module]);
            if *previous == Some(state) {
                continue;
            }
            *previous = Some(state);
            if apply_glob(items, *index, source) {
                revisions[module] += 1;
                progress = true;
            }
        }
        if !progress {
            if items.def_map.undetermined.is_empty() {
                break;
            }
            // The rest wait for imports that fail, or for each other.
            items.def_map.undetermined.clear();
            for (_, previous) in &mut globs {
                *previous = None;
            }
        }
    }
    // A single import can name several namespaces. Report a visibility error
    // only when none of them can be re-exported at the requested visibility.
    for (i, (has_visible_namespace, restricted)) in reexports.into_iter().enumerate() {
        let (false, Some(restricted)) = (has_visible_namespace, restricted) else {
            continue;
        };
        let import = &items.uses[from + i];
        let name = import
            .path
            .segments
            .last()
            .copied()
            .or(match import.kind {
                UseKind::Named(name) | UseKind::Module(name) => Some(name),
                _ => None,
            })
            .expect("named import has a name");
        let message = match restricted {
            Visibility::Crate(_) => format!(
                "`{name}` is only public within the crate, and cannot be re-exported outside"
            ),
            _ => format!("`{name}` is private, and cannot be re-exported"),
        };
        error(items, import.file, import.range, message);
    }
    for (i, remaining, initial) in pending {
        if remaining != initial {
            continue;
        }
        if let Some((segment, message)) = private_imports.remove(&i) {
            let u = &items.uses[i];
            error(items, u.file, u.path.range(segment, u.range), message);
        } else {
            report_unresolved(items, i);
        }
        let u = &items.uses[i];
        if let UseKind::Named(name) | UseKind::Module(name) = u.kind {
            items.def_map.failed_imports.insert((u.module, name));
        }
    }
    for (g, _) in globs {
        let u = &items.uses[g];
        match items.resolve(u.module, &u.path, Ns::Types) {
            Ok(Resolved::Def(Def::Module(_))) => {}
            Ok(Resolved::Def(Def::Struct(e))) if items.structs[e].is_enum() => {}
            Err(ResolveError::Private {
                segment, message, ..
            }) => {
                let range = u.path.range(segment, u.range);
                error(items, u.file, range, message);
            }
            _ => report_unresolved(items, g),
        }
    }
}

/// Whether `u` resolves directly into a completed dependency crate whose scopes
/// are already frozen during this crate's import resolution.
fn import_from_finished_crate(items: &ItemTree, u: &crate::item_tree::Use) -> bool {
    let own = items.modules[u.module].krate;
    match u.path.anchor {
        PathAnchor::DefinitionCrate(krate) => krate != own,
        PathAnchor::Global
            if u.path.edition.unwrap_or_else(|| items.edition(u.module))
                != flux_syntax::Edition::E2015 =>
        {
            u.path
                .segments
                .first()
                .and_then(|&first| {
                    items
                        .extern_crate(first, u.module)
                        .or_else(|| items.any_crate(first, u.module))
                })
                .is_some_and(|root| items.modules[root].krate != own)
        }
        PathAnchor::Plain if u.path.segments.len() >= 2 => {
            let first = u.path.segments[0];
            items.scope_binding(u.module, first, Ns::Types).is_none()
                && !items.import_may_bind(u.module, first, Ns::Types)
                && items
                    .extern_crate(first, u.module)
                    .is_some_and(|root| items.modules[root].krate != own)
        }
        _ => false,
    }
}

/// Takes one import that binds `key` out of `undetermined`; whether there
/// was one.
fn release_import(
    undetermined: &mut FxHashMap<(ModuleId, Symbol, Ns), u32>,
    key: (ModuleId, Symbol, Ns),
) -> bool {
    match undetermined.get_mut(&key) {
        None => false,
        Some(1) => undetermined.remove(&key).is_some(),
        Some(count) => {
            *count -= 1;
            true
        }
    }
}

fn error(items: &mut ItemTree, file: FileId, range: TextRange, message: impl Into<String>) {
    let mut d = Diagnostic::new(range, message);
    d.file = file;
    items.diagnostics.push(d);
}

/// A tuple constructor is imported only where all its fields are visible.
fn constructor_importable(items: &ItemTree, def: Def, module: ModuleId) -> bool {
    match def {
        Def::Struct(s) if items.structs[s].kind == StructKind::Tuple => items.structs[s]
            .fields
            .iter()
            .all(|field| items.is_visible(field.vis, module)),
        _ => true,
    }
}

/// Reexports keep the public type and the crate-private value constructor separate.
fn non_exhaustive_ctor_vis(items: &ItemTree, ns: Ns, def: Def, vis: Visibility) -> Visibility {
    if ns == Ns::Values
        && let Def::Variant(s, v) = def
        && items.structs[s].variants.as_ref().is_some_and(|variants| {
            variants[v as usize].non_exhaustive && variants[v as usize].kind != StructKind::Record
        })
    {
        return Visibility::Crate(items.modules[items.structs[s].loc.module].krate);
    }
    if ns == Ns::Values
        && let Def::Struct(s) = def
        && items.structs[s].non_exhaustive
        && matches!(vis, Visibility::Public)
    {
        return Visibility::Crate(items.modules[items.structs[s].loc.module].krate);
    }
    vis
}

/// Re-exports are limited by the visibility of the binding they name.
fn restrict_reexport(items: &ItemTree, requested: Visibility, binding: Visibility) -> Visibility {
    let visible = match requested {
        Visibility::Public => binding == Visibility::Public,
        Visibility::Crate(krate) => items.is_visible(binding, items.module_of(krate)),
        Visibility::Module(module) => items.is_visible(binding, module),
    };
    if visible { requested } else { binding }
}

/// Puts what import `index` names in its module's scope.
fn bind_import(items: &mut ItemTree, index: usize, ns: Ns, def: Def, vis: Visibility) {
    let u = &items.uses[index];
    let anonymous = matches!(u.kind, UseKind::Anonymous { .. });
    let name = match u.kind {
        UseKind::Named(name) | UseKind::Module(name) => name,
        UseKind::Anonymous { .. } => *u.path.segments.last().expect("import has a path"),
        UseKind::Glob => unreachable!("globs are applied elsewhere"),
    };
    let (module, file, range) = (u.module, u.file, u.range);
    let vis = non_exhaustive_ctor_vis(items, ns, def, vis);
    if anonymous {
        if ns == Ns::Types && matches!(def, Def::Trait(_)) {
            let traits = &mut items.def_map.scope_mut(module).anonymous_traits;
            if !traits
                .iter()
                .any(|binding| binding.def == def && binding.vis == vis)
            {
                traits.push(Binding {
                    def,
                    vis,
                    kind: BindingKind::Import,
                    file,
                    range,
                });
            }
        }
        return;
    }
    let scope = items.def_map.scope_mut(module).ns_mut(ns);
    match scope.get(&name).copied() {
        Some(existing) if matches!(existing.kind, BindingKind::Item | BindingKind::Import) => {
            // rustc reports whichever comes later.
            let (file, range) = if (existing.file, existing.range.start()) > (file, range.start()) {
                (existing.file, existing.range)
            } else {
                (file, range)
            };
            error(
                items,
                file,
                range,
                format!("the name `{name}` is defined multiple times"),
            );
        }
        _ => {
            scope.insert(
                name,
                Binding {
                    def,
                    vis,
                    kind: BindingKind::Import,
                    file,
                    range,
                },
            );
        }
    }
}

/// Reports an import that never resolved, as rustc does: the part of its
/// path that failed.
fn report_unresolved(items: &mut ItemTree, index: usize) {
    let u = &items.uses[index];
    let (file, range, path) = (u.file, u.range, u.path.clone());
    let shown = |k: usize| {
        let prefix = Path {
            segments: path.segments[..(k + 1).min(path.segments.len())].into(),
            ..path.clone()
        };
        format!("unresolved import `{prefix}`")
    };
    // A struct used as a module: `use m::S::new;`.
    for k in 0..path.segments.len().saturating_sub(1) {
        let prefix = Path {
            segments: path.segments[..=k].into(),
            ..path.clone()
        };
        if let Ok(Resolved::Def(Def::Struct(_))) = items.resolve(u.module, &prefix, Ns::Types) {
            let message = shown(k);
            return error(items, file, path.range(k, range), message);
        }
    }
    let (message, at) = match items.resolve(u.module, &path, Ns::Types) {
        Err(e @ ResolveError::Failed { .. }) => {
            let ResolveError::Failed { message, .. } = &e else {
                unreachable!()
            };
            let raw = [
                "super",
                "not supported",
                "ambiguous",
                "list of imported crates",
                "unstable library feature",
            ]
            .iter()
            .any(|w| message.contains(w));
            if raw {
                (message.clone(), e.range(&path, range))
            } else {
                (shown(e.segment()), e.range(&path, range))
            }
        }
        _ => (format!("unresolved import `{path}`"), range),
    };
    error(items, file, at, message);
}

impl ItemTree {
    /// The trait a bound names, written in `module`, and an error about
    /// it, with where it is, unless it was reported already: a private
    /// trait is still the trait.
    pub fn resolve_trait(
        &self,
        module: ModuleId,
        bound: &crate::Bound,
    ) -> (Option<TraitId>, Option<(TextRange, String)>) {
        let path = &bound.path;
        match self.resolve(module, path, Ns::Types) {
            Err(e @ ResolveError::Private { .. }) => {
                let range = e.range(path, bound.range);
                let ResolveError::Private {
                    resolved, message, ..
                } = e
                else {
                    unreachable!()
                };
                let t = match resolved {
                    Resolved::Def(Def::Trait(t)) => Some(t),
                    _ => None,
                };
                (t, Some((range, message)))
            }
            resolved => match self.trait_of(path, bound.range, resolved) {
                Ok(t) => (Some(t), None),
                Err(e) => (None, e),
            },
        }
    }

    fn trait_of(
        &self,
        path: &Path,
        range: TextRange,
        resolved: Result<Resolved, ResolveError>,
    ) -> Result<TraitId, Option<(TextRange, String)>> {
        let last = path.segments.len().saturating_sub(1);
        let at = path.range(last, range);
        let name = path.segments.get(last).copied().unwrap_or(kw::Empty);
        match resolved {
            Ok(Resolved::Def(Def::Trait(t))) => Ok(t),
            Ok(Resolved::Def(def)) => {
                let what = self.def_kind(def);
                Err(Some((at, format!("expected trait, found {what} `{name}`"))))
            }
            Ok(Resolved::Primitive(p)) => Err(Some((
                at,
                format!("expected trait, found builtin type `{p}`"),
            ))),
            Ok(Resolved::SelfType) => {
                Err(Some((at, "expected trait, found self type `Self`".into())))
            }
            Ok(_) => Err(Some((at, format!("expected trait, found `{path}`")))),
            Err(ResolveError::NotFound { module: None, .. }) => Err(Some((
                at,
                format!("cannot find trait `{name}` in this scope"),
            ))),
            Err(ResolveError::NotFound {
                module: Some(m), ..
            }) => Err(Some((
                at,
                format!("cannot find trait `{name}` in {}", self.in_module(m)),
            ))),
            Err(e @ ResolveError::Failed { .. }) => {
                let range = e.range(path, range);
                let ResolveError::Failed { message, .. } = e else {
                    unreachable!()
                };
                Err(Some((range, message)))
            }
            Err(ResolveError::Private { .. } | ResolveError::Reported) => Err(None),
        }
    }
}

/// An associated item's name, `impl` block, position, file and range.
type ItemInfo = (
    Option<Symbol>,
    Option<crate::item_tree::Owner>,
    (FileId, u32),
    FileId,
    TextRange,
);

fn item_info(items: &ItemTree, item: AssocItem) -> ItemInfo {
    match item {
        AssocItem::Function(f) => {
            let f = &items.functions[f];
            let at = (f.loc.file, f.def_range.start());
            (Some(f.name), f.owner, at, f.loc.file, f.def_range)
        }
        AssocItem::Const(c) => {
            let c = &items.consts[c];
            let at = (c.loc.file, c.def_range.start());
            (c.name, c.owner, at, c.loc.file, c.def_range)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobSource {
    Module(ModuleId),
    Enum(StructId),
}

/// Copies the names a glob import brings in; whether any were new.
fn apply_glob(items: &mut ItemTree, index: usize, source: GlobSource) -> bool {
    let u = &items.uses[index];
    let (module, vis, u_file, u_range) = (u.module, u.vis, u.file, u.range);
    let mut changed = false;
    if let GlobSource::Module(source) = source {
        let anonymous: Vec<_> = items.def_map.scopes[source.index()]
            .anonymous_traits
            .iter()
            .filter(|binding| items.is_visible(binding.vis, module))
            .map(|&binding| {
                // A glob cannot reexport an anonymous import beyond its
                // original visibility, even when importing from a parent.
                let vis = restrict_reexport(items, vis, binding.vis);
                (binding, vis)
            })
            .collect();
        let target = &mut items.def_map.scope_mut(module).anonymous_traits;
        for (binding, vis) in anonymous {
            if !target
                .iter()
                .any(|existing| existing.def == binding.def && existing.vis == vis)
            {
                target.push(Binding {
                    vis,
                    kind: BindingKind::Glob,
                    file: u_file,
                    range: u_range,
                    ..binding
                });
                changed = true;
            }
        }
    }
    for ns in [Ns::Types, Ns::Values, Ns::Macros] {
        let names: Vec<(Symbol, Binding)> = match source {
            GlobSource::Module(source) => items.def_map.scopes[source.index()]
                .ns(ns)
                .iter()
                .filter(|(name, b)| {
                    b.kind != BindingKind::AmbiguousGlob
                        && !items.def_map.is_undetermined(source, **name, ns, Some(b))
                        && items.is_visible(b.vis, module)
                        && (ns != Ns::Values || constructor_importable(items, b.def, module))
                })
                .map(|(n, b)| (*n, *b))
                .collect(),
            GlobSource::Enum(e) => enum_variants(items, e, ns),
        };
        for (name, binding) in names {
            let vis = restrict_reexport(items, vis, binding.vis);
            let vis = non_exhaustive_ctor_vis(items, ns, binding.def, vis);
            // What the name means here now, and after this glob.
            let existing = items.def_map.scopes[module.index()]
                .ns(ns)
                .get(&name)
                .copied();
            let bound = match existing {
                None => Binding {
                    def: binding.def,
                    vis,
                    kind: BindingKind::Glob,
                    file: u_file,
                    range: u_range,
                },
                Some(existing) if existing.kind != BindingKind::Glob => continue,
                Some(existing)
                    if existing.def != binding.def
                        && glob_provides(items, module, index, ns, name, existing.def) =>
                {
                    Binding {
                        kind: BindingKind::AmbiguousGlob,
                        ..existing
                    }
                }
                // This glob made it, and its source means another item now.
                Some(existing) if existing.def != binding.def => Binding {
                    def: binding.def,
                    vis,
                    ..existing
                },
                // The same item again: the more visible import counts.
                Some(existing)
                    if existing.vis != vis
                        && restrict_reexport(items, existing.vis, vis) == existing.vis =>
                {
                    Binding {
                        vis,
                        file: u_file,
                        range: u_range,
                        ..existing
                    }
                }
                Some(_) => continue,
            };
            items
                .def_map
                .scope_mut(module)
                .ns_mut(ns)
                .insert(name, bound);
            changed = true;
        }
    }
    changed
}

/// Whether a glob of `module` other than import `except` brings in `def` as
/// `name`.
fn glob_provides(
    items: &ItemTree,
    module: ModuleId,
    except: usize,
    ns: Ns,
    name: Symbol,
    def: Def,
) -> bool {
    items.uses.globs(module).any(|(index, u)| {
        index != except
            && match items.resolve(module, &u.path, Ns::Types) {
                Ok(Resolved::Def(Def::Module(source))) => items.def_map.scopes[source.index()]
                    .ns(ns)
                    .get(&name)
                    .is_some_and(|binding| {
                        binding.def == def
                            && binding.kind != BindingKind::AmbiguousGlob
                            && items.is_visible(binding.vis, module)
                            && (ns != Ns::Values
                                || constructor_importable(items, binding.def, module))
                    }),
                Ok(Resolved::Def(Def::Struct(e))) if items.structs[e].is_enum() => {
                    matches!(def, Def::Variant(of, v) if of == e && {
                        let variant = items.structs[e].variant(v);
                        variant.name == name
                            && match ns {
                                Ns::Types => true,
                                Ns::Values => variant.kind != StructKind::Record,
                                Ns::Macros => false,
                            }
                    })
                }
                _ => false,
            }
    })
}

/// The variants of enum `e` in namespace `ns`, as bindings in its scope.
fn enum_variants(items: &ItemTree, e: StructId, ns: Ns) -> Vec<(Symbol, Binding)> {
    if ns == Ns::Macros {
        return Vec::new();
    }
    let data = &items.structs[e];
    data.variants
        .iter()
        .flatten()
        .enumerate()
        .filter(|(_, v)| ns == Ns::Types || v.kind != StructKind::Record)
        .map(|(i, v)| {
            let binding = Binding {
                def: Def::Variant(e, i as u32),
                vis: non_exhaustive_ctor_vis(items, ns, Def::Variant(e, i as u32), data.loc.vis),
                kind: BindingKind::Item,
                file: data.loc.file,
                range: v.name_range,
            };
            (v.name, binding)
        })
        .collect()
}

/// Finds the type of each `impl` block from `from` on, and checks that
/// the associated functions of their types have distinct names.
fn resolve_impls(items: &mut ItemTree, from: usize) {
    let ids: Vec<_> = items.impls.iter().skip(from).map(|(id, _)| id).collect();
    for id in ids {
        let imp = &items.impls[id];
        let (module, file) = (imp.module, imp.file);
        let error = |items: &mut ItemTree, range, message: String| {
            let mut d = Diagnostic::new(range, message);
            d.file = file;
            items.diagnostics.push(d);
        };
        if let Some(bound) = imp.trait_ref.clone() {
            // The self type of a trait's block is resolved with
            // signatures; it may be any type.
            let (t, e) = items.resolve_trait(module, &bound);
            if let Some((range, message)) = e {
                error(items, range, message);
            }
            if let Some(t) = t {
                items.impls[id].trait_ = Some(t);
                items.trait_impls.entry(t).or_default().push(id);
            }
            continue;
        }
        let target = match &imp.self_ty {
            TypeRef::Path(path)
                if path
                    .as_name()
                    .is_some_and(|name| imp.generics.params.iter().any(|p| p.name == name)) =>
            {
                let range = imp.def_range;
                error(
                    items,
                    range,
                    "no nominal type found for inherent implementation".into(),
                );
                None
            }
            TypeRef::Path(path) => match items.resolve(module, path, Ns::Types) {
                Ok(Resolved::Def(Def::Struct(strukt))) => Some(ImplTarget::Struct(strukt)),
                Err(ResolveError::Private {
                    resolved: Resolved::Def(Def::Struct(strukt)),
                    segment,
                    message,
                }) => {
                    let range = path.range(segment, items.impls[id].self_range);
                    error(items, range, message);
                    Some(ImplTarget::Struct(strukt))
                }
                Ok(Resolved::Def(Def::TypeAlias(a)))
                    if let Some(target @ ImplTarget::Struct(_)) = items.alias_target(a) =>
                {
                    Some(target)
                }
                Ok(Resolved::Def(Def::TypeAlias(a)))
                    if matches!(items.alias_target(a), Some(ImplTarget::Primitive(_))) =>
                {
                    let range = items.impls[id].def_range;
                    error(
                        items,
                        range,
                        "cannot define inherent `impl` for primitive types".into(),
                    );
                    None
                }
                Ok(Resolved::Primitive(name)) if items.is_core(module) || items.is_std(module) => {
                    Some(ImplTarget::Primitive(name))
                }
                Ok(Resolved::Primitive(_)) => {
                    let range = items.impls[id].def_range;
                    error(
                        items,
                        range,
                        "cannot define inherent `impl` for primitive types".into(),
                    );
                    None
                }
                Ok(_) => {
                    let range = items.impls[id].self_range;
                    error(
                        items,
                        range,
                        "`impl` blocks for types other than structs are not supported yet".into(),
                    );
                    None
                }
                Err(e) => {
                    let range = e.range(path, items.impls[id].self_range);
                    let message = match e {
                        ResolveError::NotFound {
                            module: None,
                            segment,
                        } => {
                            format!(
                                "cannot find type `{}` in this scope",
                                path.segments[segment]
                            )
                        }
                        ResolveError::NotFound {
                            module: Some(m),
                            segment,
                        } => format!(
                            "cannot find type `{}` in {}",
                            path.segments[segment],
                            items.in_module(m)
                        ),
                        ResolveError::Failed { message, .. }
                        | ResolveError::Private { message, .. } => message,
                        // Reported where the import failed.
                        ResolveError::Reported => String::new(),
                    };
                    if !message.is_empty() {
                        error(items, range, message);
                    }
                    None
                }
            },
            TypeRef::Error => None,
            // `core`'s methods of slices.
            TypeRef::Slice(_) if items.is_core(module) => {
                Some(ImplTarget::Primitive(crate::item_tree::slice_target()))
            }
            TypeRef::Array { .. } if items.is_core(module) => {
                Some(ImplTarget::Primitive(crate::item_tree::array_target()))
            }
            // `impl dyn Tr`, in the trait's crate only, as rustc's
            // coherence says.
            TypeRef::Dyn(d) => match d.bounds.first().map(|b| items.resolve_trait(module, b)) {
                Some((Some(t), _)) => {
                    let krate = |m: crate::ModuleId| items.modules[m].krate;
                    if krate(items.traits[t].loc.module) != krate(module) {
                        let range = items.impls[id].def_range;
                        error(
                            items,
                            range,
                            "cannot define inherent `impl` for a type outside of the crate where the type is defined".into(),
                        );
                        None
                    } else {
                        Some(ImplTarget::Object(t))
                    }
                }
                _ => None,
            },
            // `core`'s methods of raw pointers.
            TypeRef::Ptr { mutable, .. } if items.is_core(module) => Some(ImplTarget::Primitive(
                crate::item_tree::raw_ptr_target(*mutable),
            )),
            _ => {
                let range = items.impls[id].def_range;
                error(
                    items,
                    range,
                    "cannot define inherent `impl` for primitive types".into(),
                );
                None
            }
        };
        let target = if let Some(ImplTarget::Struct(s)) = target
            && items.modules[items.structs[s].loc.module].krate != items.modules[module].krate
            && !items.is_core(module)
        {
            error(items, items.impls[id].def_range,
                "cannot define inherent `impl` for a type outside of the crate where the type is defined".into());
            None
        } else {
            target
        };
        items.impls[id].target = target;
    }
    // A trait method's `#[track_caller]` is its implementations' too.
    for imp in items.impls.values().skip(from) {
        let Some(t) = imp.trait_ else {
            continue;
        };
        for &f in &imp.functions {
            let declared = items.traits[t].function(items, items.functions[f].name);
            if declared.is_some_and(|declared| items.functions[declared].track_caller) {
                items.functions[f].track_caller = true;
            }
        }
    }
    for imp in items.impls.values().skip(from) {
        let Some(target) = imp.target else {
            continue;
        };
        let functions = imp.functions.iter().map(|&f| {
            let name = items.functions[f].name;
            (name, AssocItem::Function(f))
        });
        let consts = imp.consts.iter().filter_map(|&c| {
            let name = items.consts[c].name?;
            Some((name, AssocItem::Const(c)))
        });
        for (name, item) in functions.chain(consts).collect::<Vec<_>>() {
            items.assoc.entry((target, name)).or_default().push(item);
        }
    }
    // Duplicate associated items, per type with new blocks: functions and
    // constants share a namespace.
    let mut by_target: FxHashMap<ImplTarget, Vec<AssocItem>> = items
        .impls
        .values()
        .skip(from)
        .filter_map(|imp| Some((imp.target?, Vec::new())))
        .collect();
    for imp in items.impls.values() {
        if let Some(target) = imp.target
            && let Some(entry) = by_target.get_mut(&target)
        {
            entry.extend(imp.functions.iter().map(|&f| AssocItem::Function(f)));
            entry.extend(imp.consts.iter().map(|&c| AssocItem::Const(c)));
        }
    }
    let mut targets: Vec<_> = by_target.into_iter().collect();
    targets.sort_by_key(|(_, assoc)| assoc.first().map(|&a| item_info(items, a).2));
    for (target, mut assoc) in targets {
        assoc.sort_by_key(|&a| item_info(items, a).2);
        let mut seen: FxHashMap<Symbol, AssocItem> = FxHashMap::default();
        for item in assoc {
            let (name, owner, _, file, range) = item_info(items, item);
            let Some(name) = name else {
                continue;
            };
            let Some(&first) = seen.get(&name) else {
                seen.insert(name, item);
                continue;
            };
            // rustc reports the later definition when both are in one
            // block, and the earlier one otherwise.
            let (_, first_owner, _, first_file, first_range) = item_info(items, first);
            // Object targets share lookup buckets but can differ by markers.
            // Type checking compares their complete resolved dynamic types.
            if first_owner != owner && matches!(target, ImplTarget::Object(_)) {
                continue;
            }
            // Blocks for different instances of a generic struct may
            // define the same name; type checking sees which overlap.
            if first_owner != owner
                && let ImplTarget::Struct(strukt) = target
                && !items.structs[strukt].generics.is_empty()
            {
                continue;
            }
            let (file, range) = if first_owner == owner {
                (file, range)
            } else {
                (first_file, first_range)
            };
            error(
                items,
                file,
                range,
                format!("duplicate definitions with name `{name}`"),
            );
        }
    }
}
