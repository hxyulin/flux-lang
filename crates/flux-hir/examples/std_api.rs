//! List paths in the embedded std facade after cfg and name resolution.

use std::collections::{BTreeSet, HashMap};

use flux_hir::def_map::{BindingKind, Def};
use flux_hir::{
    AssocItem, Builtin, Core, FunctionId, ImplTarget, ItemTree, MacroKind, ModuleId, Visibility,
};
use flux_intern::Symbol;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Declaration {
    Function(FunctionId),
    Other(&'static str),
}

type Paths = BTreeSet<(String, Declaration)>;

struct Surface<'a> {
    items: &'a ItemTree,
    inherent: HashMap<ImplTarget, Vec<(Symbol, Declaration)>>,
    paths: Paths,
}

impl<'a> Surface<'a> {
    fn new(items: &'a ItemTree) -> Self {
        let mut inherent: HashMap<_, Vec<_>> = HashMap::new();
        for (&(target, name), candidates) in &items.assoc {
            for &candidate in candidates {
                let (vis, declaration) = match candidate {
                    AssocItem::Function(id) => {
                        (items.functions[id].loc.vis, Declaration::Function(id))
                    }
                    AssocItem::Const(id) => {
                        (items.consts[id].loc.vis, Declaration::Other("assoc_const"))
                    }
                };
                if vis == Visibility::Public {
                    inherent
                        .entry(target)
                        .or_default()
                        .push((name, declaration));
                }
            }
        }
        Self {
            items,
            inherent,
            paths: Paths::new(),
        }
    }

    fn module(&mut self, module: ModuleId, path: &str, ancestors: &mut Vec<ModuleId>) {
        if ancestors.contains(&module) {
            return;
        }
        ancestors.push(module);
        self.insert(path.into(), "module");
        let scope = &self.items.def_map.scopes[module.index()];
        for (name, binding) in scope.types.iter().chain(&scope.values).chain(&scope.macros) {
            if binding.vis == Visibility::Public && binding.kind != BindingKind::AmbiguousGlob {
                self.item(binding.def, &format!("{path}::{name}"), ancestors);
            }
        }
        ancestors.pop();
    }

    fn item(&mut self, def: Def, path: &str, ancestors: &mut Vec<ModuleId>) {
        let kind = match def {
            Def::Module(id) => {
                self.module(id, path, ancestors);
                return;
            }
            Def::Struct(id) => {
                let data = &self.items.structs[id];
                self.methods(ImplTarget::Struct(id), path);
                if let Some(variants) = &data.variants {
                    for variant in variants {
                        self.variant_fields(&variant.fields, &format!("{path}::{}", variant.name));
                    }
                    "enum"
                } else {
                    for field in &data.fields {
                        if field.vis == Visibility::Public {
                            self.insert(format!("{path}::{}", field.name), "struct_field");
                        }
                    }
                    if data.is_union { "union" } else { "struct" }
                }
            }
            Def::Trait(id) => {
                let data = &self.items.traits[id];
                for &method in &data.functions {
                    let name = self.items.functions[method].name;
                    self.paths
                        .insert((format!("{path}::{name}"), Declaration::Function(method)));
                }
                for &constant in &data.consts {
                    if let Some(name) = self.items.consts[constant].name {
                        self.insert(format!("{path}::{name}"), "assoc_const");
                    }
                }
                for ty in &data.types {
                    self.insert(format!("{path}::{}", ty.name), "assoc_type");
                }
                self.methods(ImplTarget::Object(id), &format!("<dyn {path}>"));
                "trait"
            }
            Def::Primitive(_) => "primitive",
            Def::TypeAlias(_) => "type_alias",
            Def::Const(_) => "constant",
            Def::Static(_) => "static",
            Def::Function(id) => {
                self.paths.insert((path.into(), Declaration::Function(id)));
                return;
            }
            Def::Macro(id) => match &self.items.macros[id].kind {
                MacroKind::Builtin(
                    Builtin::Derive
                    | Builtin::DeriveTrait(_)
                    | Builtin::Test
                    | Builtin::GlobalAllocator,
                )
                | MacroKind::ProcMacro(_) => "proc_macro",
                _ => "macro",
            },
            Def::Variant(id, index) => {
                self.variant_fields(self.items.structs[id].variant(index).fields, path);
                return;
            }
        };
        self.insert(path.into(), kind);
    }

    fn insert(&mut self, path: String, kind: &'static str) {
        self.paths.insert((path, Declaration::Other(kind)));
    }

    fn variant_fields(&mut self, fields: &[flux_hir::Field], path: &str) {
        self.insert(path.into(), "variant");
        for field in fields {
            self.insert(format!("{path}::{}", field.name), "struct_field");
        }
    }

    fn methods(&mut self, target: ImplTarget, path: &str) {
        if let Some(methods) = self.inherent.get(&target) {
            for (name, declaration) in methods {
                self.paths.insert((format!("{path}::{name}"), *declaration));
            }
        }
    }
}

fn main() {
    let target = match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        _ => panic!("unsupported Flux target"),
    };
    let items = &Core::get().items;
    let std = items
        .crates
        .iter()
        .find(|krate| krate.name.as_str() == "std")
        .unwrap();
    let mut surface = Surface::new(items);
    surface.module(std.root, "std", &mut Vec::new());
    for target in surface.inherent.keys().copied().collect::<Vec<_>>() {
        if let ImplTarget::Primitive(name) = target {
            surface.methods(target, &format!("<{name}>"));
        }
    }
    println!("{target}");
    for (path, declaration) in surface.paths {
        match declaration {
            Declaration::Other(kind) => println!("{path}\t{kind}"),
            Declaration::Function(id) => {
                let function = &items.functions[id];
                println!(
                    "{path}\tfunction\t{}\t{}\t{}\t{}\t{}\t{}",
                    function.params.len() + function.legacy_const_generics.len(),
                    function.is_unsafe,
                    function.is_const,
                    function.is_async,
                    function.is_variadic,
                    function.abi.name(),
                );
            }
        }
    }
}
