//! `flux build` and `flux run`: the whole pipeline, from source to an
//! executable.

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use flux_codegen::Target;
use flux_hir::SourceDb;
use flux_intern::Symbol;

use crate::BuildOptions;
use flux_metadata::diagnostics::report_all;
use flux_proc_macro_host::local::Export;

/// The crate name for a file: its stem, with anything that cannot appear
/// in an identifier replaced by `_`.
pub fn crate_name(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map_or("main".into(), |s| s.to_string_lossy());
    let name: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    } else {
        name
    }
}

/// Opt-in scoped timings. Totals are elapsed wall time, never sums of scopes.
pub struct Timings {
    start: Option<Instant>,
    total: &'static str,
    phases: Vec<(&'static str, Duration)>,
}

impl Timings {
    pub fn new(enabled: bool, total: &'static str) -> Self {
        Self {
            start: enabled.then(Instant::now),
            total,
            phases: Vec::new(),
        }
    }

    pub fn record(&mut self, phase: &'static str, duration: Duration) {
        self.phases.push((phase, duration));
    }

    pub fn time<T>(&mut self, phase: &'static str, f: impl FnOnce() -> T) -> T {
        let start = self.start.map(|_| Instant::now());
        let result = f();
        if let Some(start) = start {
            self.phases.push((phase, start.elapsed()));
        }
        result
    }

    pub fn time_lowering<T>(
        &mut self,
        f: impl FnOnce(&mut flux_codegen::LoweringTimings) -> T,
    ) -> T {
        self.time_lowering_phase("mono + keel lowering (inclusive)", f)
    }

    pub(crate) fn time_lowering_phase<T>(
        &mut self,
        phase: &'static str,
        f: impl FnOnce(&mut flux_codegen::LoweringTimings) -> T,
    ) -> T {
        let mut parts = flux_codegen::LoweringTimings::default();
        let result = self.time(phase, || f(&mut parts));
        let inclusive = self.phases.last().map_or(Duration::ZERO, |p| p.1);
        let measured = parts.roots
            + parts.collect
            + parts.substitute
            + parts.validate
            + parts.native_abi
            + parts.native_inputs
            + parts.summaries
            + parts.assemble;
        self.phases.extend([
            ("  native root discovery", parts.roots),
            ("  mono collection", parts.collect),
            ("  native ABI checks", parts.native_abi),
            ("  native inputs", parts.native_inputs),
            ("  body substitution", parts.substitute),
            ("  mir validation", parts.validate),
            ("  lowering summaries read", parts.summaries),
            ("  summarized module assembly", parts.assemble),
            ("  keel lowering", inclusive.saturating_sub(measured)),
        ]);
        if let Some((scanned, total)) = parts.scanned {
            eprintln!("mono collection scanned {scanned}/{total} instances");
        }
        if let Some((reused, total)) = parts.reused {
            eprintln!("lowering reused {reused}/{total} instances");
        }
        result
    }
}

impl Drop for Timings {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let total = start.elapsed();
            eprintln!("timings (nested scopes; do not sum):");
            for (phase, duration) in &self.phases {
                eprintln!("{phase:<38}  {duration:>10.2?}");
            }
            eprintln!("{:<38}  {total:>10.2?}", self.total);
        }
    }
}

/// Compiles `file` to an executable at `output`. `Ok(false)` means the
/// program had errors, which were reported.
pub fn build(file: &Path, output: &Path, options: BuildOptions) -> Result<bool, String> {
    compile(CompileRequest {
        file,
        crate_name: &crate_name(file),
        output,
        options,
        sources: &[],
        native: Default::default(),
        jit: None,
    })
}

/// What a program needs to run under the JIT instead of being linked.
pub struct JitProgram {
    /// Mach-O object bytes, by name.
    objects: Vec<(String, Vec<u8>)>,
    native: flux_codegen::NativeLink,
}

/// One compilation under Flux's host configuration; source crates retain their editions.
/// No Cargo profile, feature, target or rustc option is implied by this request.
pub struct CompileRequest<'a> {
    pub file: &'a Path,
    pub crate_name: &'a str,
    pub output: &'a Path,
    pub options: BuildOptions,
    /// Dependency-ordered source crates; empty for a single source file.
    pub sources: &'a [SourceInput],
    /// Native libraries and search directories from build scripts, linked
    /// with those the sources' `#[link]` attributes request.
    pub native: flux_codegen::NativeLink,
    /// Receives the program's objects instead of linking them at `output`.
    pub jit: Option<&'a std::sync::Mutex<Option<JitProgram>>>,
}

impl CompileRequest<'_> {
    /// A macro host runs during compilation. It can skip the size passes
    /// independently of the code we emit for the target program.
    pub(crate) fn object_options(&self, macro_host: bool) -> flux_codegen::ObjectOptions {
        let mut options = self.options.object_options();
        if macro_host
            && matches!(
                options.optimization,
                flux_codegen::ObjectOptimization::CompactDebug
            )
            && std::env::var_os("FLUX_EXPERIMENT_DEBUG_MACRO_HOSTS").is_some()
        {
            options.optimization =
                flux_codegen::ObjectOptimization::Tier(flux_codegen::OptimizationTier::None);
        }
        options
    }
}

#[derive(Clone)]
pub struct SourceInput {
    pub host_macros: Option<Vec<flux_hir::ProcMacro>>,
    pub compilation_dir: Option<std::path::PathBuf>,
    pub edition: flux_syntax::Edition,
    pub file: std::path::PathBuf,
    pub name: String,
    /// Canonical manifest path, package name and declared version.
    pub package_identity: Option<(std::path::PathBuf, String, Option<String>)>,
    pub dependencies: Vec<(String, usize)>,
    pub cfg: flux_hir::CrateCfg,
    pub environment: Option<std::collections::BTreeMap<String, String>>,
    /// The package comes from a registry or a Git repository. Like Cargo, the
    /// compiler does not show its warnings. An unoptimized program keeps the
    /// code that only such packages determine apart from the rest.
    pub immutable_source: bool,
}

impl SourceInput {
    pub fn standalone(file: &Path, name: &str) -> Self {
        Self {
            host_macros: None,
            compilation_dir: None,
            edition: flux_syntax::Edition::E2024,
            file: file.to_owned(),
            name: name.to_owned(),
            package_identity: None,
            dependencies: Vec::new(),
            cfg: flux_hir::CrateCfg::default(),
            environment: None,
            immutable_source: false,
        }
    }
}

// The scoped boundary includes diagnostics and destruction of compile-local data.
// It excludes CLI parsing, request construction, printing this timing report, final
// driver error formatting, program execution, and process/global teardown.
pub fn compile(request: CompileRequest<'_>) -> Result<bool, String> {
    let mut timings = Timings::new(request.options.timings, "compile scoped elapsed");
    compile_inner(request, &mut timings, None, false)
}

/// Reuses a host executable only; callers must still run it or invoke its macros.
pub fn compile_cached(
    request: CompileRequest<'_>,
    link_inputs: &crate::host_cache::LinkInputs,
    fresh_only: bool,
    prepared: Option<&std::sync::OnceLock<crate::host_cache::HostCache>>,
) -> Result<bool, String> {
    compile_host_cached(request, link_inputs, fresh_only, prepared)
}

/// Exports and executable key previously verified for a prepared macro host.
pub(crate) struct PreparedMacroCache {
    stamp: crate::flib::executable::Stamp,
    exports: Vec<Export>,
    host: crate::host_cache::HostCache,
}

/// Collects the actual macro crate before adding its executable entry point.
pub(crate) fn compile_macro_host(
    request: CompileRequest<'_>,
    runner_path: &Path,
    link_inputs: Option<&crate::host_cache::LinkInputs>,
    fresh_only: bool,
    prepared: Option<&std::sync::OnceLock<PreparedMacroCache>>,
    discover: impl FnOnce(&flux_hir::ItemTree) -> Result<Vec<Export>, String>,
    generate: impl Fn(&[Export]) -> String,
) -> Result<Option<Vec<Export>>, String> {
    request.options.validate()?;
    if let Some(exports) = fresh_macro_host(&request, &generate, link_inputs, prepared)? {
        if !fresh_only {
            eprintln!("fresh flux host {}", request.crate_name);
        }
        return Ok(Some(exports));
    }
    if fresh_only {
        return Ok(None);
    }
    if let Some(inputs) = link_inputs {
        inputs.clear();
    }
    let _strategy = crate::builtins::compilation_scope(request.options.panic_strategy)?;
    let mut timings = Timings::new(request.options.timings, "compile scoped elapsed");
    let (mut db, root, graph) = load_sources(&request, &mut timings)?;
    db.set_native_macro_host(root);
    let original = db.file(root).text().to_owned();
    let mut collected = timings.time("hir (includes module load/parse)", || {
        if let Some(suite) = crate::builtins::active() {
            flux_hir::collect_sources_on(&mut db, (*suite.items).clone(), &graph)
        } else {
            flux_hir::collect_sources(&mut db, &graph)
        }
    });
    let mut errors = db.syntax_errors();
    if collected.has_errors() || !errors.is_empty() {
        errors.extend(collected.items.diagnostics.iter().cloned());
        report_all(&db, &mut errors);
        return Ok(None);
    }
    let exports = discover(&collected.items)?;
    let runner = generate(&exports);
    let cache =
        crate::host_cache::HostCache::new(&request, Some((&runner, &original)), link_inputs)?;
    if let Some(cache) = &cache
        && cache.is_fresh(&request)?
    {
        eprintln!("fresh flux host {}", request.crate_name);
        crate::host_cache::record_exports(request.output, &exports)?;
        return Ok(Some(exports));
    }
    if let Some(inputs) = link_inputs {
        inputs.clear();
    }
    crate::host_cache::invalidate(request.output)?;
    flux_proc_macro_host::local::forget_purity(request.output);
    let host = collected.items.main_crate();
    let proc_macro = Symbol::intern("proc_macro");
    let &(_, runtime) = collected.items.crates[host.0 as usize]
        .dependencies
        .iter()
        .find(|(name, _)| *name == proc_macro)
        .ok_or("missing native procedural macro runtime")?;
    let runner = db.add(runner_path, runner);
    collected.append_crate(
        &mut db,
        runner,
        Symbol::intern("__flux_macro_runner"),
        vec![
            (Symbol::intern("__flux_macro_exports"), host),
            (proc_macro, runtime),
        ],
    );
    let hir = timings.time("hir body lowering", || {
        collected.lower_with_workers(&db, crate::backend_workers::limit().get())
    });
    if !compile_lowered(
        &request,
        &mut timings,
        db,
        hir,
        cache.as_ref(),
        true,
        Some((original.as_str(), exports.as_slice())),
    )? {
        return Ok(None);
    }
    crate::host_cache::record_exports(request.output, &exports)?;
    Ok(Some(exports))
}

/// The exports of a macro host that is still fresh, found without expanding
/// its crate: unchanged sources have the exports recorded when they were built.
fn fresh_macro_host(
    request: &CompileRequest<'_>,
    generate: impl Fn(&[Export]) -> String,
    link_inputs: Option<&crate::host_cache::LinkInputs>,
    prepared: Option<&std::sync::OnceLock<PreparedMacroCache>>,
) -> Result<Option<Vec<Export>>, String> {
    let stamp = prepared.and_then(|_| crate::host_cache::exports_stamp(request.output));
    if let Some(prior) = prepared.and_then(std::sync::OnceLock::get)
        && Some(prior.stamp) == stamp
    {
        let _strategy = crate::builtins::strategy_scope(request.options.panic_strategy)?;
        if link_inputs.is_some_and(|inputs| prior.host.matches_link_inputs(request, inputs)) {
            return prior
                .host
                .is_fresh(request)
                .map(|fresh| fresh.then(|| prior.exports.clone()));
        }
    }
    let Some(exports) = crate::host_cache::exports(request.output) else {
        return Ok(None);
    };
    let Ok(original) = std::fs::read_to_string(request.file) else {
        return Ok(None);
    };
    let _strategy = flux_metadata::builtins::strategy_scope(request.options.panic_strategy)?;
    let runner = generate(&exports);
    let generated = Some((runner.as_str(), original.as_str()));
    let Some(cache) = crate::host_cache::HostCache::new(request, generated, link_inputs)? else {
        return Ok(None);
    };
    if !cache.is_fresh(request)? {
        return Ok(None);
    }
    if let (Some(slot), Some(stamp)) = (prepared, stamp)
        && crate::host_cache::exports_stamp(request.output) == Some(stamp)
    {
        let _ = slot.set(PreparedMacroCache {
            stamp,
            exports: exports.clone(),
            host: cache,
        });
    }
    Ok(Some(exports))
}

fn compile_host_cached(
    request: CompileRequest<'_>,
    link_inputs: &crate::host_cache::LinkInputs,
    fresh_only: bool,
    prepared: Option<&std::sync::OnceLock<crate::host_cache::HostCache>>,
) -> Result<bool, String> {
    request.options.validate()?;
    let _strategy = crate::builtins::strategy_scope(request.options.panic_strategy)?;
    if let Some(cache) = prepared.and_then(std::sync::OnceLock::get)
        && cache.matches_link_inputs(&request, link_inputs)
    {
        return cache.is_fresh(&request);
    }
    let mut cache = crate::host_cache::HostCache::new(&request, None, Some(link_inputs))?;
    if let Some(current) = &cache
        && current.is_fresh(&request)?
    {
        if !fresh_only {
            eprintln!("fresh flux host {}", request.crate_name);
        }
        if let Some(slot) = prepared {
            let _ = slot.set(cache.take().expect("the script has a validated key"));
        }
        return Ok(true);
    }
    if fresh_only {
        return Ok(false);
    }
    link_inputs.clear();
    crate::host_cache::invalidate(request.output)?;
    let mut timings = Timings::new(request.options.timings, "compile scoped elapsed");
    compile_inner(request, &mut timings, cache.as_ref(), true)
}

fn load_sources(
    request: &CompileRequest<'_>,
    timings: &mut Timings,
) -> Result<(SourceDb, flux_hir::FileId, Vec<flux_hir::SourceCrate>), String> {
    let file = request.file;
    let options = request.options;
    let sources = request.sources;
    let suite = flux_metadata::builtins::active();
    // `core`'s files are parsed with the database.
    let (mut db, root) = timings.time("database + root load/parse", || {
        let mut db = suite.map_or_else(SourceDb::new, |s| s.db.fork());
        let edition = sources
            .last()
            .map_or(flux_syntax::Edition::E2024, |s| s.edition);
        let files = (sources.iter())
            .filter(|source| source.host_macros.is_none())
            .map(|source| (source.file.clone(), source.edition));
        db.read_ahead(if sources.is_empty() {
            flux_hir::ReadAhead::start([(file.to_owned(), edition)], None)
        } else {
            flux_hir::ReadAhead::start(files, None)
        });
        db.set_debug_assertions(options.debug_assertions());
        db.set_panic_strategy(options.panic_strategy);
        let root = db.load_with_edition(file, edition);
        (db, root)
    });
    let root = root?;
    if sources.is_empty()
        && (!options.debug_assertions()
            || options.panic_strategy != flux_syntax::PanicStrategy::Abort)
    {
        // A lone root is otherwise left unconfigured, which keeps them on.
        db.set_crate_cfg(root, flux_hir::CrateCfg::default())?;
    }
    let graph = timings.time("source dependency load/parse", || {
        let mut graph = Vec::new();
        for source in sources {
            let source_root = if let Some(exports) = &source.host_macros {
                db.add_proc_macro_crate(source.file.clone(), exports.clone())
            } else {
                db.load_with_edition(&source.file, source.edition)?
            };
            db.set_crate_cfg(source_root, source.cfg.clone())?;
            db.override_crate_output(source_root)?;
            if let Some(directory) = &source.compilation_dir {
                db.set_crate_directory(source_root, directory.clone())?;
            }
            if let Some(environment) = &source.environment {
                db.set_crate_env(source_root, environment.clone())?;
                db.inherit_env(flux_metadata::env::inherited_environment());
            }
            graph.push(flux_hir::SourceCrate {
                root: source_root,
                name: Symbol::intern(&source.name),
                dependencies: source
                    .dependencies
                    .iter()
                    .map(|(alias, target)| (Symbol::intern(alias), *target))
                    .collect(),
            });
        }
        Ok::<_, String>(graph)
    })?;
    Ok((db, root, graph))
}

fn compile_inner(
    request: CompileRequest<'_>,
    timings: &mut Timings,
    cache: Option<&crate::host_cache::HostCache>,
    host: bool,
) -> Result<bool, String> {
    request.options.validate()?;
    let _strategy = flux_metadata::builtins::compilation_scope(request.options.panic_strategy)?;
    let (mut db, root, graph) = load_sources(&request, timings)?;
    let crate_name = request.crate_name;
    let suite = flux_metadata::builtins::active();
    let hir = timings.time("hir (includes module load/parse)", || {
        if let Some(suite) = suite {
            if graph.is_empty() {
                flux_hir::lower_source_on(
                    &mut db,
                    (*suite.items).clone(),
                    root,
                    Symbol::intern(crate_name),
                    Vec::new(),
                )
            } else {
                flux_hir::lower_sources_on(&mut db, (*suite.items).clone(), &graph)
            }
        } else if graph.is_empty() {
            flux_hir::lower(&mut db, root, Symbol::intern(crate_name))
        } else {
            flux_hir::lower_sources(&mut db, &graph)
        }
    });
    compile_lowered(&request, timings, db, hir, cache, host, None)
}

/// Names each crate of a host's source graph by its place in it.
fn host_identities(
    items: &flux_hir::ItemTree,
) -> Result<Vec<(flux_hir::CrateId, [u8; 32])>, String> {
    let compiler = flux_metadata::flib::compiler_identity()?;
    let mut identities = flux_metadata::builtins::crate_hashes(items, compiler);
    for (index, data) in items.crates.iter().enumerate() {
        if data.root.into_raw() >= items.core.modules {
            let name = format!("flux-host-crate {index} {}", data.name);
            let identity = flux_metadata::flib::digest(name.as_bytes());
            identities.push((flux_hir::CrateId(index as u32), identity));
        }
    }
    Ok(identities)
}

/// A macro host compiles beside the target graph and can use its idle slots.
fn with_idle_slots<T>(phase: impl FnOnce() -> T) -> T {
    crate::backend_workers::with_idle_slots(std::time::Duration::ZERO, phase)
}

/// Compiles a lowered source graph. `host` marks a build script or a macro
/// host, which other jobs wait for.
fn compile_lowered(
    request: &CompileRequest<'_>,
    timings: &mut Timings,
    db: SourceDb,
    hir: flux_hir::Hir,
    cache: Option<&crate::host_cache::HostCache>,
    host: bool,
    macro_host: Option<(&str, &[Export])>,
) -> Result<bool, String> {
    let options = request.options;
    let output = request.output;
    let macro_source = macro_host.map(|(source, _)| source);
    let mut purity = None;
    let object_options = request.object_options(macro_source.is_some());
    let mut native = options.native_link(&request.native);
    let mut linked_inputs = None;
    let mut written = false;
    let suite = flux_metadata::builtins::active();
    let providers = suite.map(|s| s.providers()).transpose()?;
    let roots = providers
        .as_ref()
        .map(|(loaded, imported)| imported.required_functions(&hir.items, loaded.signatures()));
    let workers = flux_codegen::workers::limit().get();
    let typed = timings.time("types (includes const evaluation)", || {
        if let Some((loaded, imported)) = &providers {
            flux_mir::check_file_from_with_workers(
                &hir,
                loaded,
                imported,
                &roots.as_ref().expect("provider roots").functions,
                None,
                workers,
            )
        } else {
            flux_mir::check_file(&hir)
        }
    });
    let mut errors = db.syntax_errors();
    errors.extend(flux_metadata::identifiers::diagnostics(&db));
    errors.extend(hir.diagnostics.iter().cloned());
    errors.extend(typed.diagnostics.iter().cloned());
    flux_metadata::diagnostics::report_warnings(&db, &typed.warnings);
    if let Some(d) = flux_ty::check_main(&hir.items, &typed.sigs) {
        errors.push(d);
    }
    if !errors.is_empty() {
        let mut reported = errors.clone();
        report_all(&db, &mut reported);
        let mut more = timings.time("mir checks on clean bodies", || {
            if let Some((_, imported)) = &providers {
                flux_mir::check_clean_bodies_from(&hir, &typed, &errors, imported)
            } else {
                flux_mir::check_clean_bodies(&hir, &typed, &errors)
            }
        });
        flux_metadata::diagnostics::report_remaining(&db, &mut more, &reported);
        return Ok(false);
    } else {
        let mut mir = timings.time("mir build + checks", || {
            if let Some((_, imported)) = &providers {
                flux_mir::build_file_from_with_panic_strategy(
                    &hir,
                    &typed,
                    imported,
                    &roots.as_ref().expect("provider roots").functions,
                    options.panic_strategy,
                    workers,
                )
            } else {
                flux_mir::build_file_with_panic_strategy(&hir, &typed, options.panic_strategy)
            }
        });
        mir.inline_builtins(flux_metadata::builtins::inlines_functions(
            options.optimized(),
        ));
        errors.extend(mir.diagnostics.iter().cloned());
        flux_metadata::diagnostics::report_warnings(&db, &mir.warnings);
        if errors.is_empty()
            && let Some((_, exports)) = macro_host
            && options.panic_strategy == flux_syntax::PanicStrategy::Abort
        {
            purity = timings.time("macro purity", || {
                with_idle_slots(|| crate::host_purity::of(&hir, &typed.sigs, &mir, exports))
            });
        }
        if errors.is_empty() {
            let target = Target::host()
                .ok_or("flux can only compile for arm64 macOS and x86-64 Linux hosts")?;
            let units = crate::backend_units::count(options.fast_build)?;
            let program = crate::backend_units::Program::Executable;
            let host_units = program.units(options.codegen_units, options.release())?;
            let builtin_object = suite.is_some_and(|s| s.use_object(options.optimized()));
            // A host's own lowering emits all functions that it reaches, which
            // a staged object would define a second time.
            let whole_host = host && !builtin_object;
            let hashes = if builtin_object || units.get() > 1 {
                crate::semantic::graph_hashes(&hir.items)?
            } else {
                Vec::new()
            };
            let compilation =
                (builtin_object || units.get() > 1).then(|| flux_codegen::Compilation {
                    kind: flux_codegen::OutputKind::Executable,
                    crate_hashes: &hashes,
                    imported: &[],
                    required_functions: roots.as_ref().map_or(&[][..], |roots| &roots.functions),
                    required_instances: roots.as_ref().map_or(&[][..], |roots| &roots.instances),
                    builtin_object,
                    defer_shared: false,
                });
            let lowered = if units.get() > 1 {
                let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
                    flux_codegen::lower_partitioned_crate(
                        &hir,
                        &typed,
                        &mir,
                        compilation.expect("partitioned ABI selected"),
                        parts,
                    )
                };
                if options.timings {
                    timings.time_lowering(|parts| lower(Some(parts)))
                } else {
                    lower(None)
                }
            } else if whole_host {
                // Edit-stable names let several threads lower the program.
                let identities = host_identities(&hir.items)?;
                timings.time_lowering(|parts| {
                    with_idle_slots(|| {
                        flux_codegen::lower_program(
                            &hir,
                            &typed,
                            &mir,
                            &identities,
                            object_options.optimization,
                            Some(parts),
                            None,
                        )
                    })
                })
            } else if options.timings {
                timings.time_lowering(|parts| {
                    with_idle_slots(|| {
                        flux_codegen::lower_with_requirements_and_timings(
                            &hir,
                            &typed,
                            &mir,
                            compilation,
                            parts,
                        )
                    })
                })
            } else {
                with_idle_slots(|| {
                    flux_codegen::lower_with_requirements_and_timings(
                        &hir,
                        &typed,
                        &mir,
                        compilation,
                        &mut Default::default(),
                    )
                })
            };
            let mut lowered = match lowered {
                Ok(lowered) => lowered,
                Err(found) => {
                    errors.extend(found);
                    report_all(&db, &mut errors);
                    return Ok(false);
                }
            };
            if host {
                flux_codegen::release(mir);
            }
            let objects = if units.get() > 1 {
                timings.time("backend units (parallel inclusive)", || {
                    crate::backend_units::compile(
                        lowered.module,
                        units,
                        target,
                        output,
                        options.panic_strategy,
                    )
                })?
            } else if whole_host
                && crate::backend_units::splits(&lowered, program, host_units, options.release())?
            {
                // A graph with `syn` has thousands of functions.
                timings.time("backend units (parallel inclusive)", || {
                    with_idle_slots(|| {
                        crate::backend_units::compile_program(
                            &mut lowered,
                            host_units,
                            program,
                            "0",
                            target,
                            output,
                            object_options,
                            options.timings,
                            None,
                        )
                    })
                })?
            } else {
                let module = &mut lowered.module;
                let object = if options.timings {
                    let (result, backend) = timings.time("backend (inclusive)", || {
                        with_idle_slots(|| {
                            flux_codegen::compile_object_with_options_and_timings(
                                module,
                                target,
                                object_options,
                            )
                        })
                    });
                    for (name, duration) in [
                        ("  backend verify", backend.verify),
                        ("  backend optimize", backend.optimize),
                        ("  backend native codegen", backend.codegen),
                        ("  backend assemble", backend.assemble),
                    ] {
                        if let Some(duration) = duration {
                            timings.phases.push((name, duration));
                        }
                    }
                    result.map_err(|error| error.to_string())?
                } else {
                    let result = with_idle_slots(|| {
                        flux_codegen::compile_object_with_options(module, target, object_options)
                    });
                    result.map_err(|error| error.to_string())?
                };
                vec![object]
            };
            for library in &hir.items.native_libraries {
                native.add_library(*library);
            }
            let names: Vec<_> = (0..objects.len())
                .map(|index| format!("flux-{index}"))
                .collect();
            let mut inputs: Vec<_> = objects
                .iter()
                .zip(&names)
                .map(|(bytes, name)| flux_codegen::ObjectInput { name, bytes })
                .collect();
            if builtin_object {
                inputs.push(flux_codegen::ObjectInput {
                    name: "flux-builtins",
                    bytes: suite
                        .expect("native suite selected")
                        .object
                        .as_deref()
                        .expect("native object exists"),
                });
            }
            if let Some(jit) = request.jit {
                let objects = inputs
                    .iter()
                    .map(|input| (input.name.to_owned(), input.bytes.to_vec()))
                    .collect();
                *jit.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(JitProgram { objects, native });
            } else if request.options.jit {
                let interpreter = std::env::current_exe().map_err(|e| e.to_string())?;
                timings.time("jit image", || {
                    flux_codegen::jit::write_image(&inputs, &native, &interpreter, output)
                })?;
                written = true;
            } else {
                let (warnings, consumed) = timings.time("link", || {
                    flux_codegen::link_objects_with_inputs(&inputs, target, output, &native)
                        .map_err(|error| error.to_string())
                })?;
                linked_inputs = Some(consumed);
                written = true;
                for warning in warnings {
                    eprintln!("warning: {warning}");
                }
            }
        }
    }
    report_all(&db, &mut errors);
    if written && let Some(cache) = cache {
        timings.time("host freshness record", || {
            cache.record(request, &hir.items, macro_source, linked_inputs.as_ref())
        })?;
    }
    if written && macro_host.is_some() {
        // The record names the program's content, so it follows the link.
        match purity {
            Some(purity) => flux_proc_macro_host::local::record_purity(output, purity)?,
            None => flux_proc_macro_host::local::forget_purity(output),
        }
    }
    if host {
        flux_codegen::release((hir, typed, providers, db));
    }
    Ok(errors.is_empty())
}

/// Builds `file` into a temporary executable and runs it with `args`,
/// returning its exit code (128 plus the signal if one killed it).
/// Runs `compile` with stderr sent to `path`, if given, and restores it
/// afterwards. `fluxc run` runs the program after this returns, so the
/// program writes to the original stderr.
pub fn with_compiler_output<T>(
    path: Option<&Path>,
    compile: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    use std::os::fd::AsFd;
    let Some(path) = path else {
        return compile();
    };
    let file =
        std::fs::File::create(path).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let saved =
        rustix::io::fcntl_dupfd_cloexec(std::io::stderr().as_fd(), 3).map_err(|e| e.to_string())?;
    rustix::stdio::dup2_stderr(&file).map_err(|e| e.to_string())?;
    let result = compile();
    rustix::stdio::dup2_stderr(&saved).map_err(|e| e.to_string())?;
    result
}

/// A program compiled for the JIT, with its arguments, waiting for the
/// process's main thread.
static PENDING_JIT: std::sync::Mutex<Option<(JitProgram, Vec<String>)>> =
    std::sync::Mutex::new(None);

/// Whether this process is a fluxc, which [`jit_exec`] makes able to run
/// images. The test harness of a crate that compiles programs is not.
static RUNS_IMAGES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether to write build scripts and macro hosts as JIT images. Only a build
/// starts these programs, and it starts most of them once, so they gain most
/// from [`flux_codegen::jit::command`]. They also need no link. A program
/// with native link inputs of its own is linked.
pub fn host_images(native: &flux_codegen::NativeLink) -> bool {
    RUNS_IMAGES.load(std::sync::atomic::Ordering::Relaxed)
        && *native == flux_codegen::NativeLink::default()
        && std::env::current_exe().is_ok_and(|path| flux_codegen::jit::supports(&path))
}

/// Runs the JIT image that fluxc was started with, when the kernel started
/// it for an image's `#!` line: `fluxc __jit-exec IMAGE ARGS...`.
pub fn jit_exec() -> Option<ExitCode> {
    RUNS_IMAGES.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut args = std::env::args_os().skip(1);
    if args.next()? != flux_codegen::jit::EXEC_ARGUMENT {
        return None;
    }
    let Some(image) = args.next() else {
        eprintln!("error: expected a JIT image");
        return Some(ExitCode::from(2));
    };
    // The image's path is the program's name, as an executable's would be.
    let argv: Vec<String> = std::iter::once(image.clone())
        .chain(args)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    Some(
        match flux_codegen::jit::run_image(Path::new(&image), &argv) {
            Ok(code) => ExitCode::from(code as u8),
            Err(message) => {
                eprintln!("error: {message}");
                ExitCode::from(2)
            }
        },
    )
}

/// Runs the program [`run_jit`] compiled, if any, and returns its exit code.
/// Call it on the process's main thread, which the program's `std` treats as
/// its main thread, after the compiler's thread has finished.
pub fn run_pending_jit() -> Option<ExitCode> {
    let (JitProgram { objects, native }, argv) = PENDING_JIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()?;
    let inputs: Vec<_> = objects
        .iter()
        .map(|(name, bytes)| flux_codegen::ObjectInput { name, bytes })
        .collect();
    Some(match flux_codegen::jit::run(&inputs, &native, &argv) {
        Ok(status) => ExitCode::from(status as u8),
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    })
}

/// Compiles `file` for [`run_pending_jit`], which runs it in this process
/// under keel's JIT without writing an executable.
pub fn run_jit(file: &Path, options: BuildOptions, args: &[String]) -> Result<ExitCode, String> {
    let program = std::sync::Mutex::new(None);
    let output = std::env::temp_dir().join(format!("flux-jit-{}", std::process::id()));
    if !compile(CompileRequest {
        file,
        crate_name: &crate_name(file),
        output: &output,
        options,
        sources: &[],
        native: Default::default(),
        jit: Some(&program),
    })? {
        return Ok(ExitCode::FAILURE);
    }
    let program = program
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ok_or("the program was not compiled to objects")?;
    let mut argv = vec![file.display().to_string()];
    argv.extend_from_slice(args);
    *PENDING_JIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((program, argv));
    Ok(ExitCode::SUCCESS)
}

pub fn run(file: &Path, options: BuildOptions, args: &[String]) -> Result<ExitCode, String> {
    let output = std::env::temp_dir().join(format!(
        "flux-run-{}-{}",
        std::process::id(),
        crate_name(file)
    ));
    if !build(file, &output, options)? {
        return Ok(ExitCode::FAILURE);
    }
    let status = std::process::Command::new(&output).args(args).status();
    let _ = std::fs::remove_file(&output);
    let status = status.map_err(|e| format!("cannot run {}: {e}", output.display()))?;
    Ok(ExitCode::from(exit_code(status)))
}

pub fn exit_code(status: std::process::ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return code as u8;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128u8.wrapping_add(signal as u8);
        }
    }
    1
}
