//! Flux compilation of procedural macro source graphs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flux_hir::def_map::{BindingKind, Def};
use flux_hir::{CrateCfg, ItemTree, ProcMacro, ProcMacroKind, Visibility};
use flux_intern::Symbol;
use flux_syntax::Edition;
use flux_syntax::ast::{self, AstNode};

use crate::build::{CompileRequest, SourceInput};
use flux_proc_macro_host::local::{self, Export};

pub fn build_host(
    source: &Path,
    name: &str,
    edition: Edition,
    output: &Path,
) -> Result<Vec<ProcMacro>, String> {
    let mut input = SourceInput::standalone(source, name);
    input.edition = edition;
    build_host_graph(vec![input], output, Default::default(), None, false)?
        .ok_or_else(|| "cannot compile procedural macro host with flux".into())
}

pub fn build_host_graph(
    sources: Vec<SourceInput>,
    output: &Path,
    native: flux_codegen::NativeLink,
    link_inputs: Option<&crate::host_cache::LinkInputs>,
    fresh_only: bool,
) -> Result<Option<Vec<ProcMacro>>, String> {
    MacroHost::prepare(sources, output, native, fresh_only)?.build(link_inputs, fresh_only, None)
}

/// The source graph and generated entry paths of a native macro host.
pub struct MacroHost {
    requested_source: PathBuf,
    requested_output: PathBuf,
    source: PathBuf,
    directory: PathBuf,
    executable: PathBuf,
    runner: PathBuf,
    name: String,
    cfg: HashSet<String>,
    sources: Vec<SourceInput>,
    native: flux_codegen::NativeLink,
    cache: OnceLock<crate::build::PreparedMacroCache>,
}

impl MacroHost {
    pub fn prepare(
        mut sources: Vec<SourceInput>,
        output: &Path,
        native: flux_codegen::NativeLink,
        fresh_only: bool,
    ) -> Result<Self, String> {
        let root = sources.last().ok_or("missing macro root source")?;
        let requested_source = root.file.clone();
        let name = root.name.clone();
        let mut cfg = native_cfg()?;
        for symbol in &root.cfg.names {
            cfg.insert(symbol.to_string());
        }
        for (key, value) in &root.cfg.values {
            cfg.insert(format!("{key}={value:?}"));
        }
        if !fresh_only {
            std::fs::create_dir_all(output)
                .map_err(|e| format!("cannot create macro host directory: {e}"))?;
        }
        let directory = output.canonicalize().map_err(|e| e.to_string())?;
        let source = requested_source.canonicalize().map_err(|e| e.to_string())?;
        // A checked host snapshot includes the generated runtime sources.
        let runtime = if fresh_only {
            runtime_input(&directory)
        } else {
            runtime(&directory)?
        };
        for source in &mut sources {
            for (_, dependency) in &mut source.dependencies {
                *dependency += 1;
            }
            if source.host_macros.is_none() {
                if source
                    .dependencies
                    .iter()
                    .any(|(alias, _)| alias == "proc_macro")
                {
                    return Err("proc_macro is reserved for the native token API".into());
                }
                source.dependencies.push(("proc_macro".into(), 0));
            }
        }
        let root = sources.last_mut().ok_or("missing macro root source")?;
        root.file = source.clone();
        root.cfg.names.push(Symbol::intern("proc_macro"));
        sources.insert(0, runtime);
        Ok(Self {
            requested_source,
            requested_output: output.to_owned(),
            source,
            executable: directory.join("host"),
            runner: directory.join("runner.rs"),
            directory,
            name,
            cfg,
            sources,
            native,
            cache: OnceLock::new(),
        })
    }

    pub fn probe(
        &self,
        link_inputs: &crate::host_cache::LinkInputs,
    ) -> Result<Option<Vec<ProcMacro>>, String> {
        // The prepared paths must still be the paths selected by this plan.
        if self.requested_source.canonicalize().ok().as_ref() != Some(&self.source)
            || self.requested_output.canonicalize().ok().as_ref() != Some(&self.directory)
        {
            return Ok(None);
        }
        self.build(Some(link_inputs), true, Some(&self.cache))
    }

    fn build(
        &self,
        link_inputs: Option<&crate::host_cache::LinkInputs>,
        fresh_only: bool,
        prepared: Option<&OnceLock<crate::build::PreparedMacroCache>>,
    ) -> Result<Option<Vec<ProcMacro>>, String> {
        let exports = crate::build::compile_macro_host(
            CompileRequest {
                file: &self.source,
                crate_name: &self.name,
                output: &self.executable,
                options: crate::BuildOptions {
                    panic_strategy: flux_syntax::PanicStrategy::Abort,
                    optimize: false,
                    fast_build: false,
                    optimize_build_script: false,
                    timings: false,
                    debug_assertions: None,
                    codegen_units: None,
                    lto: false,
                    strip: None,
                    jit: crate::build::host_images(&self.native),
                },
                sources: &self.sources,
                native: self.native.clone(),
                jit: None,
            },
            &self.runner,
            link_inputs,
            fresh_only,
            prepared,
            |items| discover_exports(items, &self.cfg),
            generate_runner,
        )?;
        Ok(exports.map(|exports| local::descriptors(&self.executable, exports)))
    }
}

/// Writes the `proc_macro` crate that macro hosts use below `directory`.
pub fn runtime(directory: &Path) -> Result<SourceInput, String> {
    std::fs::create_dir_all(directory.join("runtime")).map_err(|e| e.to_string())?;
    flux_proc_macro::write_sources(&directory.join("runtime")).map_err(|e| e.to_string())?;
    Ok(runtime_input(directory))
}

fn runtime_input(directory: &Path) -> SourceInput {
    SourceInput {
        edition: Edition::E2024,
        file: directory.join("runtime/lib.rs"),
        name: "proc_macro".into(),
        dependencies: Vec::new(),
        package_identity: None,
        host_macros: None,
        compilation_dir: None,
        environment: None,
        cfg: CrateCfg::default(),
        immutable_source: false,
    }
}

fn generate_runner(exports: &[Export]) -> String {
    let mut arms = String::new();
    for export in exports {
        let invocation = if export.kind == ProcMacroKind::Attribute {
            format!(
                "{{ let entry: fn(__flux_proc_macro::TokenStream, __flux_proc_macro::TokenStream) -> __flux_proc_macro::TokenStream = ::__flux_macro_exports::{}; entry(attribute, input) }}",
                export.function
            )
        } else {
            format!(
                "{{ let entry: fn(__flux_proc_macro::TokenStream) -> __flux_proc_macro::TokenStream = ::__flux_macro_exports::{}; entry(input) }}",
                export.function
            )
        };
        arms.push_str(&format!("{:?} => {invocation},\n", export.name));
    }
    format!(
        r#"
extern crate proc_macro as __flux_proc_macro;
fn main() {{
    // `host_purity` does not count the entropy behind hash seeds as an
    // input of a macro, because no macro of this process sees it.
    ::std::hash::RandomState::__flux_seed_thread([0x666c_7578_2d68_6f73, 0x742d_6861_7368_2d31]);
    __flux_proc_macro::__flux_serve(|name, attribute, input| {{
        let output = match name {{
            {arms}
            _ => return ::std::result::Result::Err("unknown procedural macro".to_owned()),
        }};
        ::std::result::Result::Ok(output)
    }}).expect("procedural macro host failed");
}}
"#
    )
}

fn native_cfg() -> Result<HashSet<String>, String> {
    let mut cfg: HashSet<_> = flux_metadata::target::cfg(true)?.into_iter().collect();
    cfg.insert("proc_macro".into());
    Ok(cfg)
}

fn discover_exports(items: &ItemTree, cfg: &HashSet<String>) -> Result<Vec<Export>, String> {
    let host = items.main_crate();
    let root = items.module_of(host);
    let mut names = HashSet::new();
    let mut entries = HashSet::new();
    let mut exports = Vec::new();
    for (id, data) in items.functions.iter() {
        if data.loc.module != root || data.owner.is_some() || data.is_extern {
            continue;
        }
        let tree = items.files[&data.loc.file].parse.tree();
        let Some(function) = ast::Fn::cast(tree.node(data.node)) else {
            continue;
        };
        let mut declarations = local::function_exports(function, cfg)?;
        let Some(export) = declarations.pop() else {
            continue;
        };
        if !declarations.is_empty() {
            return Err("duplicate procedural macro entry attribute".into());
        }
        if data.loc.vis != Visibility::Public {
            return Err("procedural macro functions must be public".into());
        }
        validate_entry(function)?;
        if !names.insert(export.name.clone()) {
            return Err("duplicate procedural macro export".into());
        }
        entries.insert(id);
        exports.push(export);
    }

    if items
        .exported_macros
        .keys()
        .any(|(krate, _)| *krate == host)
    {
        return Err("macro_rules exports in proc-macro crates are not supported".into());
    }
    let scope = &items.def_map.scopes[root.into_raw() as usize];
    let bindings = scope
        .types
        .values()
        .chain(scope.values.values())
        .chain(scope.macros.values())
        .chain(&scope.anonymous_traits);
    if bindings
        .filter(|binding| binding.vis == Visibility::Public)
        .any(|binding| {
            binding.kind != BindingKind::Item
                || !matches!(binding.def, Def::Function(id) if entries.contains(&id))
        })
    {
        return Err("proc-macro crates cannot export non-macro items".into());
    }
    Ok(exports)
}

fn validate_entry(function: ast::Fn<'_>) -> Result<(), String> {
    if function.generic_param_list().is_some()
        || function.where_clause().is_some()
        || function.async_token().is_some()
        || function.unsafe_token().is_some()
        || function.abi().is_some()
        || function.const_token().is_some()
    {
        return Err("qualified or generic native macro entries are not supported yet".into());
    }
    if function.param_list().is_some_and(|params| {
        params
            .syntax()
            .descendants()
            .any(|node| node.kind() == flux_syntax::SyntaxKind::IMPL_TRAIT_TYPE)
    }) {
        return Err(
            "impl trait parameters in procedural macro entries are not supported yet".into(),
        );
    }
    Ok(())
}
