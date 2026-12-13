//! Driver for explicit Fluxlib compilation.

use crate::build::SourceInput;
use crate::semantic::Capability;
use crate::semantic::{
    self, CheckedCrate, DependencyState, crate_hash_with_indices, write_checked_with_indices,
};
use crate::{BuildOptions, CrateType};
use flux_hir::flib::{Encode, Encoder};
use flux_metadata::diagnostics::report_all;
use flux_metadata::flib::freshness::{MacroFreshness, Snapshot};
use flux_mir::imported::ImportedMir;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

#[path = "check_bodies.rs"]
mod check_bodies;

#[path = "check_dependencies.rs"]
mod check_dependencies;

#[path = "specialization_object.rs"]
pub mod specialization_object;

pub fn library(
    file: &Path,
    output: &Path,
    name: &str,
    options: BuildOptions,
    metadata_only: bool,
    externs: &[(String, std::path::PathBuf)],
) -> Result<bool, String> {
    compile(
        &SourceInput::standalone(file, name),
        output,
        options,
        CrateType::Lib,
        metadata_only,
        externs,
    )
}

/// Compiles one source crate against a closed set of checked Flux libraries.
pub fn compile(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    kind: CrateType,
    metadata_only: bool,
    externs: &[(String, std::path::PathBuf)],
) -> Result<bool, String> {
    compile_native(
        input,
        output,
        options,
        kind,
        metadata_only,
        ExternalLibraries {
            externs,
            dependency_files: None,
            cache: None,
        },
        &Default::default(),
    )
}

/// Direct import aliases and, for a package build, its complete artifact paths.
#[derive(Clone, Copy)]
pub struct ExternalLibraries<'a> {
    pub externs: &'a [(String, std::path::PathBuf)],
    pub dependency_files: Option<&'a [&'a Path]>,
    pub cache: Option<&'a semantic::FreshArtifacts>,
}

impl ExternalLibraries<'_> {
    fn macro_freshness(self) -> MacroFreshness {
        if self.dependency_files.is_some() {
            MacroFreshness::Cargo
        } else {
            MacroFreshness::Reexpand
        }
    }
}

pub fn compile_native(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    kind: CrateType,
    metadata_only: bool,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
) -> Result<bool, String> {
    compile_native_pipelined(
        input,
        ArtifactOutput {
            path: output,
            pipeline: None,
            specializations: None,
            check: false,
        },
        options,
        kind,
        metadata_only,
        libraries,
        native,
    )
}

fn warnings_path(output: &Path) -> std::path::PathBuf {
    let mut path = output.as_os_str().to_owned();
    path.push(".warnings");
    path.into()
}

/// Outputs whose warnings this process has printed. Several roots can reuse
/// one library.
static SHOWN_WARNINGS: std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Lets the next build in this process print every warning again.
pub fn forget_shown_warnings() {
    SHOWN_WARNINGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Clears all process-wide check and warning caches owned by `flib_build`.
pub(crate) fn clear_caches() {
    check_bodies::clear();
    check_dependencies::clear();
    forget_shown_warnings();
}

/// Returns `(checked_body_functions, checked_dependency_cached, shown_warnings)`.
pub(crate) fn cache_stats() -> (usize, bool, usize) {
    let shown = SHOWN_WARNINGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len();
    (
        check_bodies::entry_count(),
        check_dependencies::is_cached(),
        shown,
    )
}

fn first_report(output: &Path) -> bool {
    let mut shown = SHOWN_WARNINGS.lock().expect("no panic while recording");
    shown.insert(output.to_owned())
}

/// Keeps the warnings of a compilation for builds that reuse its output.
fn save_warnings(output: &Path, warnings: &str) {
    first_report(output);
    let path = warnings_path(output);
    let _ = if warnings.is_empty() {
        std::fs::remove_file(path)
    } else {
        flux_metadata::flib::write_atomic(&path, warnings.as_bytes())
    };
}

pub fn replay_warnings(output: &Path) {
    if first_report(output)
        && let Ok(warnings) = std::fs::read_to_string(warnings_path(output))
    {
        eprint!("{warnings}");
    }
}

pub type PublishMetadata<'a> = dyn Fn(&[u8]) -> Result<(), String> + 'a;

pub struct ArtifactOutput<'a> {
    pub path: &'a Path,
    pub pipeline: Option<PipelinedLibrary<'a>>,
    pub specializations: Option<specialization_object::Specializations>,
    pub check: bool,
}

/// The build owns this staging directory and publishes its archives only
/// after the remaining native compilation succeeds.
pub struct PipelinedLibrary<'a> {
    pub directory: &'a Path,
    pub output: &'a Path,
    pub publish: Option<&'a PublishMetadata<'a>>,
}

enum DependencyMir {
    Owned(Box<ImportedMir>),
    Shared(Arc<ImportedMir>),
}

impl DependencyMir {
    fn as_ref(&self) -> &ImportedMir {
        match self {
            Self::Owned(mir) => mir,
            Self::Shared(mir) => mir,
        }
    }
}

enum CheckDependencies {
    Cached(Arc<ImportedMir>),
    Load(check_dependencies::Key),
}

struct CompileMode {
    kind: CrateType,
    options: BuildOptions,
    metadata_only: bool,
    check: bool,
    checked_only: bool,
    whole_program: bool,
    link_dependency_objects: bool,
    capability: Capability,
    defer_functions: bool,
    archive_read: semantic::ArchiveRead,
    workers: usize,
    overlap: bool,
    units: std::num::NonZeroUsize,
    cache_specializations: bool,
}

impl CompileMode {
    fn new(
        options: BuildOptions,
        kind: CrateType,
        metadata_only: bool,
        check: bool,
        libraries: ExternalLibraries<'_>,
        native: &flux_codegen::NativeLink,
        has_externs: bool,
    ) -> Result<Self, String> {
        // A checked executable is recorded like a metadata-only library: it
        // links nothing and depends only on its dependencies' interfaces.
        let checked_only = kind == CrateType::Bin && metadata_only;
        let whole_program =
            kind == CrateType::Bin && !metadata_only && whole_program_native(native);
        let link_dependency_objects = kind == CrateType::Bin && !whole_program && !metadata_only;
        let capability = if metadata_only {
            Capability::Metadata
        } else {
            Capability::Object
        };
        // Standalone inputs keep eager verification. Managed graphs decode a
        // dependency's function records when something first uses them.
        let defer_functions = !cfg!(debug_assertions)
            && libraries.dependency_files.is_some()
            && libraries.cache.is_some();
        let archive_read = if (kind == CrateType::Lib || checked_only) && defer_functions {
            semantic::ArchiveRead::Metadata
        } else {
            semantic::ArchiveRead::Full
        };
        let workers = flux_codegen::workers::limit().get();
        let overlap = defer_functions
            && has_externs
            && workers > 1
            && flux_metadata::builtins::needs_activation();
        let units = backend_units(options, kind, whole_program)?;
        let cache_specializations = cache_specializations(options, kind, libraries)
            && !metadata_only
            && link_dependency_objects
            && units.get() == 1
            && native_cutoff_enabled();
        Ok(Self {
            kind,
            options,
            metadata_only,
            check,
            checked_only,
            whole_program,
            link_dependency_objects,
            capability,
            defer_functions,
            archive_read,
            workers,
            overlap,
            units,
            cache_specializations,
        })
    }
}

struct LoadedDependencies {
    state: DependencyState,
    deferred: Option<semantic::DependencyInputs>,
    checked_dependencies: Vec<u8>,
    checked_identities: usize,
    all_linkable: bool,
    recheck: semantic::Recheck,
    specialization_checksums: Option<Vec<u8>>,
    demand_inputs: Option<semantic::DependencyInputs>,
    check_dependencies: Option<CheckDependencies>,
    body_checksums: Option<Vec<u8>>,
}

fn load_dependency_stage(
    input: &SourceInput,
    output: &Path,
    pipeline_directory: Option<&Path>,
    mode: &CompileMode,
    libraries: ExternalLibraries<'_>,
    timings: &mut crate::build::Timings,
) -> Result<LoadedDependencies, String> {
    use semantic::Recheck;
    let paths: Vec<_> = libraries
        .externs
        .iter()
        .map(|(_, path)| path.clone())
        .collect();
    let dependency_phase = if mode.overlap {
        "built-ins and dependency artifact load"
    } else {
        flux_metadata::builtins::activate_selected()?;
        "dependency artifact load"
    };
    timings.time(dependency_phase, || {
        let load = |state: DependencyState, dependencies: semantic::DependencyInputs| {
            let all_linkable = dependencies.all_linkable(pipeline_directory);
            let mut checked_dependencies = Vec::new();
            let mut checked_identities = 0;
            if (mode.kind == CrateType::Lib || mode.checked_only)
                && libraries.dependency_files.is_some()
                && input.host_macros.is_none()
                && let Ok(root) = std::fs::read(&input.file)
            {
                checked_dependencies = dependencies.identities();
                if !checked_dependencies.is_empty() {
                    checked_dependencies.extend_from_slice(&flux_metadata::flib::digest(&root));
                    checked_identities = checked_dependencies.len();
                    checked_dependencies.extend_from_slice(&dependencies.checksums());
                }
            }
            let (recheck, exact) = if checked_dependencies.is_empty() {
                (Recheck::Full, false)
            } else {
                semantic::reusable_library(
                    output,
                    &checked_dependencies,
                    checked_identities,
                    libraries.cache,
                )
                .ok()
                .filter(|(manifest, ..)| mode.metadata_only || manifest.linkable)
                .map_or((Recheck::Full, false), |(_, recheck, exact)| {
                    (recheck, exact)
                })
            };
            let specialization_checksums =
                (mode.cache_specializations && all_linkable).then(|| dependencies.checksums());
            // Changed dependency metadata is loaded, and so validated, up
            // front, even when its interface leaves this crate's check valid.
            let defer_ir = recheck != Recheck::Full && exact;
            let key = (mode.check && !defer_ir)
                .then(|| check_dependencies::Key::for_daemon_check(&dependencies))
                .flatten();
            let body_checksums = (mode.check && crate::session::daemon_serving())
                .then(flux_metadata::builtins::payload_checksum)
                .flatten()
                .map(|builtins| {
                    let checksums = dependencies.checksums();
                    if checksums.is_empty() {
                        builtins.to_vec()
                    } else {
                        checksums
                    }
                });
            let (state, check_dependencies) = if let Some((state, mir)) =
                key.as_ref().and_then(|key| key.reuse(&dependencies.roots))
            {
                if mode.options.timings {
                    eprintln!("reused check dependencies for {}", input.name);
                }
                (state, Some(CheckDependencies::Cached(mir)))
            } else {
                (
                    state.load_inputs(
                        &dependencies,
                        defer_ir,
                        mode.defer_functions,
                        mode.link_dependency_objects,
                    )?,
                    key.map(CheckDependencies::Load),
                )
            };
            let (deferred, demand_inputs) = if defer_ir {
                (Some(dependencies), None)
            } else {
                let demand =
                    specialization_checksums.is_some() && large_specialization_graph(&state);
                (None, demand.then_some(dependencies))
            };
            Ok::<_, String>(LoadedDependencies {
                state,
                deferred,
                checked_dependencies,
                checked_identities,
                all_linkable,
                recheck,
                specialization_checksums,
                demand_inputs,
                check_dependencies,
                body_checksums,
            })
        };
        std::thread::scope(|scope| {
            // Discovery only needs identities, which are known before
            // decoding the compiler-owned prefix.
            let mut pending = if mode.overlap {
                let known = semantic::embedded_hashes()?;
                let paths = &paths;
                let files = libraries.dependency_files;
                let cache = libraries.cache;
                let archive_read = mode.archive_read;
                let workers = mode.workers;
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        flux_codegen::workers::with_limit(workers - 1, || {
                            semantic::DependencyInputs::resolve(
                                paths,
                                &known,
                                files,
                                cache,
                                archive_read,
                            )
                        })
                    })
                    .ok()
            } else {
                None
            };
            let mut resolve = |state: &DependencyState| match pending.take() {
                Some(worker) => worker.join().expect("dependency discovery panicked"),
                None => state.resolve(
                    &paths,
                    libraries.dependency_files,
                    libraries.cache,
                    mode.archive_read,
                ),
            };
            if mode.overlap {
                let mut loaded = None;
                let workers = mode.workers;
                flux_metadata::builtins::activate_selected_while(&mut |db, items, sigs| {
                    loaded = Some(flux_codegen::workers::with_limit(workers - 1, || {
                        let state =
                            flux_metadata::flib::time("dependency state initialization", || {
                                DependencyState::from_interface(db, items, sigs)
                            })?;
                        let dependencies = resolve(&state)?;
                        load(state, dependencies)
                    }));
                })?;
                if let Some(loaded) = loaded {
                    return loaded;
                }
            }
            let state =
                flux_metadata::flib::time("dependency state initialization", DependencyState::new)?;
            let dependencies = resolve(&state)?;
            load(state, dependencies)
        })
    })
}

type ExternAliases = (
    Vec<(String, [u8; 32])>,
    Vec<(flux_intern::Symbol, flux_hir::CrateId)>,
);

fn resolve_extern_aliases(
    externs: &[(String, std::path::PathBuf)],
    state: &DependencyState,
) -> Result<ExternAliases, String> {
    let mut aliases = Vec::new();
    let mut imports = Vec::new();
    for ((alias, _), &hash) in externs.iter().zip(&state.roots) {
        if imports
            .iter()
            .any(|(name, _)| name == &flux_intern::Symbol::intern(alias))
        {
            return Err(format!("duplicate external crate alias `{alias}`"));
        }
        if matches!(
            alias.as_str(),
            "core" | "alloc" | "std" | "self" | "super" | "crate"
        ) {
            return Err(format!("external crate alias `{alias}` is reserved"));
        }
        let dependency = state
            .dependencies
            .iter()
            .find(|d| d.hash == hash)
            .ok_or("missing loaded dependency")?;
        imports.push((flux_intern::Symbol::intern(alias), dependency.krate));
        aliases.push((alias.clone(), hash));
    }
    Ok((aliases, imports))
}

fn prepare_eager_semantics(
    state: &mut DependencyState,
    check_dependencies: Option<CheckDependencies>,
) -> Result<(flux_ty::flib::LoadedTypes, DependencyMir), String> {
    let loaded = prepare_types(state)?;
    let imported = match check_dependencies {
        Some(CheckDependencies::Cached(mir)) => DependencyMir::Shared(mir),
        Some(CheckDependencies::Load(key)) => {
            let imported = prepare_mir(state)?;
            DependencyMir::Shared(check_dependencies::retain(
                key,
                state,
                loaded.signatures(),
                imported,
            ))
        }
        _ => DependencyMir::Owned(Box::new(prepare_mir(state)?)),
    };
    Ok((loaded, imported))
}

fn load_deferred_semantics(
    dependencies: &[semantic::Dependency],
    objects: &mut Vec<(std::path::PathBuf, Vec<u8>)>,
    deferred: semantic::DependencyInputs,
    dependency_counts: flux_hir::ItemCounts,
    mode: &CompileMode,
    timings: &mut crate::build::Timings,
) -> Result<(flux_ty::flib::LoadedTypes, DependencyMir), String> {
    // Use the same immutable archives and loading order. Their HIR gets the
    // same IDs on the fresh built-in prefix. Keep the source HIR and its
    // already executed macro calls rather than collecting the source again.
    let mut checked = timings.time("deferred dependency IR", || {
        DependencyState::new()?.load_inputs(
            &deferred,
            false,
            mode.defer_functions,
            mode.link_dependency_objects,
        )
    })?;
    if checked.items.counts() != dependency_counts || checked.dependencies != dependencies {
        return Err("dependency mappings changed while loading deferred IR".into());
    }
    let (loaded, imported) = prepare_semantics(&mut checked)?;
    *objects = checked.objects;
    Ok((loaded, DependencyMir::Owned(Box::new(imported))))
}

fn configure_root_source(
    state: &mut DependencyState,
    input: &SourceInput,
    options: BuildOptions,
) -> Result<flux_hir::FileId, String> {
    let root = if let Some(exports) = &input.host_macros {
        state
            .db
            .add_proc_macro_crate(input.file.clone(), exports.clone())
    } else {
        state.db.load_with_edition(&input.file, input.edition)?
    };
    state.db.set_debug_assertions(options.debug_assertions());
    state.db.set_panic_strategy(options.panic_strategy);
    state.db.set_crate_cfg(root, input.cfg.clone())?;
    state.db.override_crate_output(root)?;
    // Rustc sets this cfg only for procedural macro crates. Their unit tests
    // compile the crate itself, not a host for its macros.
    if input.host_macros.is_none()
        && (input.cfg.names).contains(&flux_intern::Symbol::intern("proc_macro"))
    {
        state.db.set_native_macro_host(root);
    }
    if let Some(directory) = &input.compilation_dir {
        state.db.set_crate_directory(root, directory.clone())?;
    }
    if let Some(package) = package(input) {
        state.db.set_crate_package(root, package);
    }
    if let Some(environment) = &input.environment {
        state.db.set_crate_env(root, environment.clone())?;
        state
            .db
            .inherit_env(flux_metadata::env::inherited_environment());
    }
    Ok(root)
}

#[allow(clippy::too_many_arguments)]
fn compute_published_hash(
    mode: &CompileMode,
    input: &SourceInput,
    hir: &flux_hir::Hir,
    typed: &flux_ty::TypedFile,
    mir: &flux_mir::FileMir,
    own: flux_hir::CrateId,
    own_indices: &flux_hir::flib::CrateIndices,
    hash: [u8; 32],
    dependencies: &[semantic::Dependency],
    configuration: &[u8],
    timings: &mut crate::build::Timings,
) -> Result<[u8; 32], String> {
    // Dependents built without optimization read only a library's interface,
    // so an edit that keeps it lets them be reused.
    if mode.kind == CrateType::Lib
        && !mode.options.optimized()
        && input.host_macros.is_none()
        && hir.items.crates[own.0 as usize].package.is_some()
    {
        let checked = CheckedCrate {
            items: &hir.items,
            sigs: &typed.sigs,
            mir,
            krate: own,
            hash,
            content: hash,
            dependencies,
            object: None,
            required_instances: &[],
            freshness: None,
        };
        timings.time("interface hash", || {
            semantic::interface_hash(
                &checked,
                own_indices,
                configuration,
                |function| instantiated(&hir.items, function),
                mode.check,
            )
        })
    } else {
        Ok(hash)
    }
}

struct NativeCodegenContext<'a> {
    mode: &'a CompileMode,
    input: &'a SourceInput,
    output: &'a Path,
    pipeline: &'a Option<PipelinedLibrary<'a>>,
    target: flux_codegen::Target,
    effective_native: &'a flux_codegen::NativeLink,
    db: &'a flux_hir::SourceDb,
    hir: &'a flux_hir::Hir,
    typed: &'a flux_ty::TypedFile,
    mir: &'a flux_mir::FileMir,
    own: flux_hir::CrateId,
    own_indices: &'a flux_hir::flib::CrateIndices,
    hash: [u8; 32],
    published: [u8; 32],
    hashes: &'a [(flux_hir::CrateId, [u8; 32])],
    identities: &'a [(flux_hir::CrateId, [u8; 32])],
    dependencies: &'a [semantic::Dependency],
    dependency_objects: &'a [(std::path::PathBuf, Vec<u8>)],
    configuration: &'a [u8],
    imported_crates: &'a [flux_hir::CrateId],
    builtin_object: bool,
    roots: &'a flux_mir::imported::RequiredRoots,
    function_summary: &'a std::cell::OnceCell<Option<flux_mir::imported::FunctionSummary>>,
}

struct NativeCodegenOutput {
    object: Option<Vec<Vec<u8>>>,
    object_requirements: Vec<flux_ty::Instance>,
    linked: Option<LinkedExecutable>,
    own_files: Option<Option<Vec<crate::backend_units::ObjectFile>>>,
    imported_symbols: Option<[u8; 32]>,
}

fn lower_and_compile_native(
    ctx: &NativeCodegenContext<'_>,
    specialization_inputs: Option<(HashSet<String>, specialization_object::Specializations)>,
    demand_cache: Option<specialization_object::Cache>,
    demand_inputs: Option<&semantic::DependencyInputs>,
    timings: &mut crate::build::Timings,
) -> Result<NativeCodegenOutput, String> {
    let mut result = NativeCodegenOutput {
        object: None,
        object_requirements: Vec::new(),
        linked: None,
        own_files: None,
        imported_symbols: None,
    };
    if ctx.mode.metadata_only {
        return Ok(result);
    }
    let options = ctx.mode.options;
    // An intermediate library emits definitions reachable from its own
    // interface. The final executable loads the complete artifact graph
    // and supplies the outstanding requirements of every dependency.
    let (codegen_roots, required_instances) = if ctx.mode.kind == CrateType::Bin {
        let functions: Vec<_> = ctx
            .roots
            .functions
            .iter()
            .copied()
            .filter(|function| {
                !ctx.mode.whole_program || function.into_raw() < ctx.hir.items.core.functions
            })
            .collect();
        (functions, ctx.roots.instances.as_slice())
    } else {
        (Vec::new(), &[][..])
    };
    // Whole-program lowering retains its ownership and cross-crate inlining.
    let partitioned_program =
        ctx.mode.whole_program && !ctx.builtin_object && ctx.mode.units.get() > 1;
    // No other object names an executable's own symbols, so they can use
    // the crate's edit-stable identity and keep their names across edits.
    let symbol_hashes: Vec<_> = if ctx.mode.kind == CrateType::Bin {
        let mut stable = ctx.hashes.to_vec();
        *stable.last_mut().expect("the crate itself is listed") =
            *ctx.identities.last().expect("the crate itself is listed");
        stable
    } else {
        let mut published_hashes = ctx.hashes.to_vec();
        published_hashes
            .last_mut()
            .expect("the crate itself is listed")
            .1 = ctx.published;
        published_hashes
    };
    let compilation =
        (!ctx.mode.whole_program || ctx.builtin_object).then(|| flux_codegen::Compilation {
            kind: match ctx.mode.kind {
                CrateType::Lib => flux_codegen::OutputKind::Library(ctx.own),
                CrateType::Bin => flux_codegen::OutputKind::Executable,
            },
            crate_hashes: &symbol_hashes,
            imported: ctx.imported_crates,
            required_functions: &codegen_roots,
            required_instances,
            builtin_object: ctx.builtin_object,
        });
    if let Some((native_symbols, mut specializations)) = specialization_inputs {
        let linked = (|| {
            let compilation = compilation.expect("separate executable uses checked dependencies");
            let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
                flux_codegen::lower_native_object(
                    ctx.hir,
                    ctx.typed,
                    ctx.mir,
                    flux_codegen::Compilation {
                        required_instances: &[],
                        ..compilation
                    },
                    flux_codegen::NativeDefinitions {
                        dependencies: &native_symbols,
                        specializations: Some(&specializations.symbols),
                        specialization_roots: None,
                    },
                    options.object_options().optimization,
                    parts,
                )
            };
            let mut module = if options.timings {
                timings.time_lowering(|parts| lower(Some(parts)))
            } else {
                lower(None)
            }
            .ok()?;
            let (objects, _) =
                compile_executable_object(&mut module, ctx.target, ctx.output, options, timings)
                    .ok()?;
            link_executable(
                ExecutableLink {
                    output: ctx.output,
                    target: ctx.target,
                    name: &ctx.input.name,
                    options,
                    native: ctx.effective_native,
                    dependencies: ctx.dependency_objects,
                    objects: &objects,
                    specialization: Some(specializations.bytes()),
                },
                timings,
            )
            .ok()
        })();
        if let Some(linked) = linked {
            specializations.publish(ctx.output, timings);
            result.linked = Some(linked);
        }
    }
    if result.linked.is_none()
        && let Some((cache, dependencies)) = demand_cache.zip(demand_inputs)
        && let Some(compilation) = compilation
    {
        let demand = DemandSpecialization {
            cache,
            dependencies,
            compilation,
            codegen: (ctx.hir, ctx.typed, ctx.mir),
        };
        result.linked = specialize_on_demand(
            demand,
            ExecutableLink {
                output: ctx.output,
                target: ctx.target,
                name: &ctx.input.name,
                options,
                native: ctx.effective_native,
                dependencies: ctx.dependency_objects,
                objects: &[],
                specialization: None,
            },
            timings,
        )
        .inspect_err(|error| {
            if options.timings {
                eprintln!("Selective specialization failed: {error}");
            }
        })
        .ok();
    }
    if result.linked.is_some() {
        return Ok(result);
    }
    let mut lowered = if ctx.mode.units.get() == 1
        && ctx.mode.link_dependency_objects
        && !ctx.dependency_objects.is_empty()
        && native_cutoff_enabled()
    {
        let (defined, symbols) = timings.time("native dependency symbols", || {
            dependency_symbols(ctx.dependency_objects)
        })?;
        result.imported_symbols = Some(symbols);
        let compilation = compilation.expect("separate executable has native requirements");
        let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
            flux_codegen::lower_native_object(
                ctx.hir,
                ctx.typed,
                ctx.mir,
                compilation,
                flux_codegen::NativeDefinitions {
                    dependencies: &defined,
                    specializations: None,
                    specialization_roots: None,
                },
                options.object_options().optimization,
                parts,
            )
        };
        if options.timings {
            timings.time_lowering(|parts| lower(Some(parts)))
        } else {
            lower(None)
        }
    } else if let Some(compilation) = compilation
        && ctx.mode.units.get() > 1
    {
        timings.time("mono + keel lowering", || {
            flux_codegen::lower_partitioned_crate(ctx.hir, ctx.typed, ctx.mir, compilation)
        })
    } else {
        let optimization = options.object_options().optimization;
        let reuse = if partitioned_program && crate::session::daemon_serving() {
            Some(program_reuse(
                &ctx.hir.items,
                ctx.output,
                ctx.own,
                ctx.own_indices,
                ctx.dependencies,
                ctx.configuration,
                ctx.identities,
            )?)
        } else {
            None
        };
        let body = |function| {
            reuse
                .as_ref()
                .and_then(|(_, _, bodies): &ProgramBodies| bodies(function))
        };
        let reuse = reuse
            .as_ref()
            .map(|&(program, environment, _)| flux_codegen::ProgramReuse {
                program,
                environment,
                body: &body,
            });
        let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
            if partitioned_program {
                flux_codegen::lower_program(
                    ctx.hir,
                    ctx.typed,
                    ctx.mir,
                    ctx.identities,
                    optimization,
                    parts,
                    reuse.as_ref(),
                )
            } else {
                flux_codegen::lower_with_optimization(
                    ctx.hir,
                    ctx.typed,
                    ctx.mir,
                    compilation,
                    optimization,
                    parts,
                )
            }
        };
        if options.timings {
            timings.time_lowering(|parts| lower(Some(parts)))
        } else {
            timings.time("mono + keel lowering", || lower(None))
        }
    }
    .map_err(|mut errors| {
        report_all(ctx.db, &mut errors);
        "cannot lower crate".to_owned()
    })?;
    result.object_requirements = std::mem::take(&mut lowered.required_instances);
    if let Some(publish) = ctx.pipeline.as_ref().and_then(|stage| stage.publish) {
        let metadata = timings.time("pipeline metadata", || {
            write_checked_with_indices(
                CheckedCrate {
                    items: &ctx.hir.items,
                    sigs: &ctx.typed.sigs,
                    mir: ctx.mir,
                    krate: ctx.own,
                    hash: ctx.published,
                    content: ctx.hash,
                    dependencies: ctx.dependencies,
                    object: None,
                    required_instances: &result.object_requirements,
                    freshness: None,
                },
                ctx.own_indices,
                &[],
                ctx.function_summary,
            )
        })?;
        publish(&metadata)?;
    }
    let object = if partitioned_program {
        let objects = timings.time("backend units (parallel inclusive)", || {
            crate::backend_units::compile_program(
                &mut lowered,
                ctx.mode.units,
                crate::backend_units::Program::Whole,
                "0",
                ctx.target,
                ctx.output,
                options.object_options(),
                options.timings,
            )
        })?;
        // Freeing a whole program's functions takes about 0.2 s; the
        // link does not need to wait for it.
        let module = std::mem::take(&mut lowered.module);
        let _ = std::thread::Builder::new()
            .name("flux release module".into())
            .spawn(move || drop(module));
        objects
    } else if ctx.mode.units.get() > 1 {
        timings.time("backend units (parallel inclusive)", || {
            crate::backend_units::compile(
                lowered.module,
                ctx.mode.units,
                ctx.target,
                ctx.output,
                options.panic_strategy,
            )
        })?
    } else if ctx.mode.kind == CrateType::Bin && ctx.mode.link_dependency_objects {
        let (objects, files) =
            compile_executable_object(&mut lowered, ctx.target, ctx.output, options, timings)?;
        result.own_files = Some(files);
        objects
    } else if ctx.mode.kind == CrateType::Lib
        && crate::backend_units::splits(
            &lowered,
            crate::backend_units::Program::Library,
            library_units(options)?,
        )?
    {
        timings.time("backend units (parallel inclusive)", || {
            crate::backend_units::compile_program(
                &mut lowered,
                library_units(options)?,
                crate::backend_units::Program::Library,
                &crate::backend_units::salt(&ctx.hash),
                ctx.target,
                ctx.output,
                options.object_options(),
                options.timings,
            )
        })?
    } else {
        vec![compile_object(&mut lowered, ctx.target, options, timings)?]
    };
    result.object = Some(object);
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn finish_executable(
    ctx: &NativeCodegenContext<'_>,
    codegen: NativeCodegenOutput,
    macro_freshness: MacroFreshness,
    timings: &mut crate::build::Timings,
) -> Result<(), String> {
    let (warnings, consumed_native, native_before) = match codegen.linked {
        Some(result) => result,
        None => link_executable(
            ExecutableLink {
                output: ctx.output,
                target: ctx.target,
                name: &ctx.input.name,
                options: ctx.mode.options,
                native: ctx.effective_native,
                dependencies: ctx.dependency_objects,
                objects: codegen
                    .object
                    .as_deref()
                    .expect("executable compilation emits an object"),
                specialization: None,
            },
            timings,
        )?,
    };
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    // As `freshness_configuration` lists them for an executable.
    let dependency_hashes: Vec<_> = ctx
        .dependencies
        .iter()
        .map(|d| d.hash)
        .chain(ctx.dependencies.iter().map(|d| d.content))
        .collect();
    let freshness = Snapshot::capture_with_indices(
        &ctx.hir.items,
        ctx.own,
        ctx.own_indices,
        ctx.configuration,
        &dependency_hashes,
        macro_freshness,
    )?;
    let stable_native = stable_native(ctx.effective_native, &consumed_native, native_before);
    let relink = match codegen.own_files {
        Some(files) if !ctx.mode.options.optimized() => {
            let symbols = match codegen.imported_symbols {
                Some(symbols) => Some(symbols),
                None => dependency_symbols(ctx.dependency_objects)
                    .ok()
                    .map(|(_, hash)| hash),
            };
            symbols.and_then(|symbols| {
                relink_inputs(
                    ctx.output,
                    files,
                    codegen.object.as_deref(),
                    ctx.dependency_objects,
                    &ctx.hir.items.native_libraries,
                    symbols,
                )
            })
        }
        _ => None,
    };
    crate::artifact_cache::record(
        ctx.output,
        freshness.as_ref(),
        ctx.hash,
        stable_native,
        relink,
    )
}

fn finish_library(
    ctx: &NativeCodegenContext<'_>,
    codegen: NativeCodegenOutput,
    macro_freshness: MacroFreshness,
    mut checked_dependencies: Vec<u8>,
    body_observed_inputs: bool,
) -> Result<(), String> {
    let dependency_hashes: Vec<_> = ctx.dependencies.iter().map(|d| d.hash).collect();
    let freshness = if ctx.input.host_macros.is_some() {
        Snapshot::capture_macro_wrapper(
            &ctx.hir.items,
            ctx.own,
            ctx.own_indices,
            ctx.configuration,
            &dependency_hashes,
        )
    } else {
        Snapshot::capture_with_indices(
            &ctx.hir.items,
            ctx.own,
            ctx.own_indices,
            ctx.configuration,
            &dependency_hashes,
            macro_freshness,
        )
    }?;
    // Only archives whose source executed macros need an expansion
    // recheck. Ordinary edits go directly to the full loader.
    let checked_dependencies = if !checked_dependencies.is_empty()
        && ctx.hir.items.crates[ctx.own.0 as usize].expanded_host_macros()
    {
        checked_dependencies.push(u8::from(!body_observed_inputs));
        checked_dependencies.as_slice()
    } else {
        &[]
    };
    let bytes = write_checked_with_indices(
        CheckedCrate {
            items: &ctx.hir.items,
            sigs: &ctx.typed.sigs,
            mir: ctx.mir,
            krate: ctx.own,
            hash: ctx.published,
            content: ctx.hash,
            dependencies: ctx.dependencies,
            object: codegen
                .object
                .map(flux_metadata::flib::pack_objects)
                .transpose()
                .map_err(|e| e.to_string())?,
            required_instances: &codegen.object_requirements,
            freshness: freshness.as_ref(),
        },
        ctx.own_indices,
        checked_dependencies,
        ctx.function_summary,
    )?;
    let destination = ctx
        .pipeline
        .as_ref()
        .map_or(ctx.output, |stage| stage.output);
    flux_metadata::flib::write_atomic(destination, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", destination.display()))
}

pub fn compile_native_pipelined(
    input: &SourceInput,
    ArtifactOutput {
        path: output,
        pipeline,
        specializations,
        check,
    }: ArtifactOutput<'_>,
    options: BuildOptions,
    kind: CrateType,
    metadata_only: bool,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
) -> Result<bool, String> {
    debug_assert!(pipeline.is_none() || (kind == CrateType::Lib && !metadata_only));
    options.validate()?;
    let _strategy = flux_metadata::builtins::strategy_scope(options.panic_strategy)?;
    let mode = CompileMode::new(
        options,
        kind,
        metadata_only,
        check,
        libraries,
        native,
        !libraries.externs.is_empty(),
    )?;
    let mut timings = crate::build::Timings::new(options.timings, "compile scoped elapsed");
    let LoadedDependencies {
        mut state,
        deferred,
        checked_dependencies,
        checked_identities,
        all_linkable,
        recheck,
        specialization_checksums,
        demand_inputs,
        check_dependencies,
        body_checksums,
    } = load_dependency_stage(
        input,
        output,
        pipeline.as_ref().map(|stage| stage.directory),
        &mode,
        libraries,
        &mut timings,
    )?;
    let (aliases, imports) = resolve_extern_aliases(libraries.externs, &state)?;
    let builtin_count = state
        .items
        .crates
        .iter()
        .filter(|c| c.root.into_raw() < state.items.core.modules)
        .count();
    let loaded_hashes: Vec<_> = state
        .dependencies
        .iter()
        .filter(|d| d.krate.0 as usize >= builtin_count)
        .map(|d| (d.krate, d.hash))
        .collect();
    if mode.capability == Capability::Object && !mode.whole_program && !all_linkable {
        return Err("a dependency Fluxlib has no native object".into());
    }
    let specialization_cache = specialization_checksums.as_deref().and_then(|checksums| {
        timings.time("dependency specialization cache read", || {
            specialization_object::Cache::open(output, checksums, specializations)
        })
    });
    let mut demand_cache = demand_inputs.as_ref().and_then(|_| {
        specialization_cache
            .as_ref()
            .filter(|cache| cache.needs_build())?;
        specialization_object::Cache::open_demand(output, specialization_checksums.as_deref()?)
    });
    let dependency_items = (demand_cache.is_none()
        && specialization_cache
            .as_ref()
            .is_some_and(specialization_object::Cache::needs_build))
    .then(|| state.items.clone());
    let semantic_inputs = if deferred.is_some() {
        None
    } else {
        Some(prepare_eager_semantics(&mut state, check_dependencies)?)
    };
    let dependency_counts = state.items.counts();
    let root = configure_root_source(&mut state, input, options)?;
    let collected = timings.time("hir (includes module load/parse)", || {
        flux_hir::collect_source_on(
            &mut state.db,
            state.items,
            root,
            flux_intern::Symbol::intern(&input.name),
            imports,
        )
    });
    let own = collected.items.main_crate();
    let macro_freshness = libraries.macro_freshness();
    let configuration = configuration(
        input,
        options,
        kind,
        mode.capability,
        &aliases,
        native,
        macro_freshness,
    )?;
    let own_indices = flux_hir::flib::CrateIndices::collect(&collected.items, own);
    let reused_library = |hash, minimum| {
        semantic::reusable_library(
            output,
            &checked_dependencies,
            checked_identities,
            libraries.cache,
        )
        .is_ok_and(|(manifest, recheck, _)| {
            let mut actual = manifest.dependencies;
            let mut expected: Vec<_> = state.dependencies.iter().map(|d| d.hash).collect();
            actual.sort_unstable();
            expected.sort_unstable();
            manifest.content == hash
                && manifest.name == input.name
                && (metadata_only || manifest.linkable)
                && actual == expected
                && recheck >= minimum
        })
    };
    // An executable links its dependencies' code, so its hash covers that
    // code, not just the interfaces a library's hash covers.
    let hash_dependencies: std::borrow::Cow<'_, [semantic::Dependency]> =
        if kind == CrateType::Bin && !mode.checked_only {
            state
                .dependencies
                .iter()
                .map(|d| semantic::Dependency {
                    hash: d.content,
                    ..d.clone()
                })
                .collect()
        } else {
            std::borrow::Cow::Borrowed(&state.dependencies)
        };
    let observation_count = collected.items.crates[own.0 as usize].observation_count();
    let pre_lower_hash = if recheck == semantic::Recheck::Collect && !collected.has_errors() {
        let hash = crate_hash_with_indices(
            &collected.items,
            own,
            &own_indices,
            &hash_dependencies,
            &configuration,
        )?;
        if reused_library(hash, semantic::Recheck::Collect)
            && state.db.syntax_errors().is_empty()
            && flux_metadata::identifiers::diagnostics(&state.db).is_empty()
        {
            eprintln!("Reused {} after expansion", input.name);
            replay_warnings(output);
            return Ok(true);
        }
        Some(hash)
    } else {
        None
    };
    let mut hir = timings.time("hir body lowering", || collected.lower(&state.db));
    let body_observed_inputs =
        hir.items.crates[own.0 as usize].observation_count() != observation_count;
    let hash = match pre_lower_hash {
        Some(hash) if !body_observed_inputs => hash,
        _ => crate_hash_with_indices(
            &hir.items,
            own,
            &own_indices,
            &hash_dependencies,
            &configuration,
        )?,
    };
    let mut effective_native = options.native_link(native);
    for library in &hir.items.native_libraries {
        effective_native.add_library(*library);
    }
    // Lowering has already executed host macros and recorded their actual
    // tokens, hygiene and observations in `hash`. Do not bypass current errors.
    if state.db.syntax_errors().is_empty()
        && flux_metadata::identifiers::diagnostics(&state.db).is_empty()
        && hir.diagnostics.is_empty()
    {
        let reusable = if kind == CrateType::Bin && !mode.checked_only {
            crate::artifact_cache::is_semantically_fresh(output, hash, &effective_native)
        } else {
            reused_library(hash, recheck.min(semantic::Recheck::LowerBodies))
        };
        if reusable {
            eprintln!("Reused {} after expansion", input.name);
            replay_warnings(output);
            return Ok(true);
        }
    }
    let (loaded, imported) = if let Some(checked) = semantic_inputs {
        checked
    } else {
        load_deferred_semantics(
            &state.dependencies,
            &mut state.objects,
            deferred.expect("IR is loaded or deferred"),
            dependency_counts,
            &mode,
            &mut timings,
        )?
    };
    let hashes: Vec<_> = state
        .dependencies
        .iter()
        .map(|d| (d.krate, d.hash))
        .chain(std::iter::once((own, hash)))
        .collect();
    // Type identities survive source edits, in this crate and its consumers.
    let identities = crate_identities(&hir.items, &hashes)?;
    loaded.signatures().type_ids.set_crate_hashes(&identities);
    let mut imported = match imported {
        DependencyMir::Owned(imported)
            if kind == CrateType::Lib
                && mode.defer_functions
                && flux_metadata::builtins::active()
                    .is_some_and(|suite| suite.use_object(options.optimized())) =>
        {
            DependencyMir::Owned(Box::new(imported.share_builtin_templates()))
        }
        imported => imported,
    };
    let roots = timings.time("imported call targets", || {
        imported
            .as_ref()
            .required_functions(&hir.items, loaded.signatures())
    });
    let mut body_cache = body_checksums.as_deref().and_then(|checksums| {
        timings.time("function inference cache setup", || {
            check_bodies::Cache::new(
                &hir,
                own,
                &own_indices,
                &state.dependencies,
                checksums,
                &configuration,
            )
        })
    });
    let typed = timings.time(
        "types (includes const evaluation)",
        || match &mut body_cache {
            Some(cache) => flux_mir::check_file_from_with_inference(
                &hir,
                &loaded,
                imported.as_ref(),
                &roots.functions,
                cache,
            ),
            None => flux_mir::check_file_from(&hir, &loaded, imported.as_ref(), &roots.functions),
        },
    );
    if options.timings
        && let Some(cache) = &body_cache
    {
        eprintln!(
            "reused {} function inference results for {}",
            cache.reused(),
            input.name
        );
    }
    if let Some(error) = imported.as_ref().mir().deferred_error() {
        return Err(error.to_string());
    }
    let mut errors = state.db.syntax_errors();
    errors.extend(flux_metadata::identifiers::diagnostics(&state.db));
    errors.extend(hir.diagnostics.iter().cloned());
    errors.extend(typed.diagnostics.iter().cloned());
    let mut warnings = String::new();
    let mut report_warnings = |new: &[_]| {
        if !input.hide_warnings {
            let new = flux_metadata::diagnostics::render_warnings(&state.db, new);
            eprint!("{new}");
            warnings += &new;
        }
    };
    report_warnings(&typed.warnings);
    if kind == CrateType::Bin
        && let Some(error) = flux_ty::check_main(&hir.items, &typed.sigs)
    {
        errors.push(error);
    }
    if !errors.is_empty() {
        let mut reported = errors.clone();
        report_all(&state.db, &mut reported);
        let mut more = timings.time("mir checks on clean bodies", || {
            flux_mir::check_clean_bodies_from(&hir, &typed, &errors, imported.as_ref())
        });
        flux_metadata::diagnostics::report_remaining(&state.db, &mut more, &reported);
        return Ok(false);
    }
    let local_mir = timings.time("mir build + checks", || {
        flux_mir::build_local_file_from_with_workers(
            &hir,
            &typed,
            imported.as_ref(),
            &roots.functions,
            options.panic_strategy,
            flux_codegen::workers::limit().get(),
        )
    });
    if let Some(error) = imported
        .as_ref()
        .mir()
        .deferred_error()
        .or_else(|| local_mir.deferred_error())
    {
        return Err(error.to_string());
    }
    errors.extend(local_mir.diagnostics.iter().cloned());
    report_warnings(&local_mir.warnings);
    if !errors.is_empty() {
        report_all(&state.db, &mut errors);
        return Ok(false);
    }
    let target = flux_codegen::Target::host().ok_or("unsupported host target")?;
    let imported_crates: Vec<_> = if mode.whole_program {
        Vec::new()
    } else {
        loaded_hashes.iter().map(|&(krate, _)| krate).collect()
    };
    let builtin_object = flux_metadata::builtins::active()
        .is_some_and(|suite| suite.use_object(options.optimized()));
    let specialization_inputs = specialization_cache
        .filter(|_| demand_cache.is_none())
        .filter(|_| !roots.instances.is_empty())
        .and_then(|cache| {
            let DependencyMir::Owned(imported) = &mut imported else {
                return None;
            };
            let native = timings
                .time("native dependency symbols", || {
                    native_function_symbols(&state.objects)
                })
                .ok()?;
            let dependency_hashes = &hashes[..hashes.len() - 1];
            let object = cache.prepare(
                dependency_items.map(|items| (items, &loaded, imported.as_mut())),
                &native,
                None,
                flux_codegen::Compilation {
                    kind: flux_codegen::OutputKind::DependencySpecializations,
                    crate_hashes: dependency_hashes,
                    imported: &imported_crates,
                    builtin_object,
                    required_functions: &[],
                    required_instances: &[],
                },
                (
                    target,
                    options.object_options(),
                    library_units(options).ok()?,
                ),
                &mut timings,
            )?;
            Some((native, object))
        })
        .or_else(|| {
            let object = demand_cache.as_mut()?.take_object()?;
            Some((native_function_symbols(&state.objects).ok()?, object))
        });
    if let Some(error) = imported.as_ref().mir().deferred_error() {
        return Err(error.to_string());
    }
    let (mir, shared_chunks) = match imported {
        DependencyMir::Owned(imported) => (imported.finish(local_mir), None),
        // A check writes only this crate's MIR. Imported templates stay in
        // the snapshot and have already been used by the checker.
        DependencyMir::Shared(imported) => (
            local_mir,
            options
                .timings
                .then(|| imported.mir().deferred_functions.chunk_counts()),
        ),
    };
    let published = compute_published_hash(
        &mode,
        input,
        &hir,
        &typed,
        &mir,
        own,
        &own_indices,
        hash,
        &state.dependencies,
        &configuration,
        &mut timings,
    )?;
    let function_summary = std::cell::OnceCell::new();
    let codegen_ctx = NativeCodegenContext {
        mode: &mode,
        input,
        output,
        pipeline: &pipeline,
        target,
        effective_native: &effective_native,
        db: &state.db,
        hir: &hir,
        typed: &typed,
        mir: &mir,
        own,
        own_indices: &own_indices,
        hash,
        published,
        hashes: &hashes,
        identities: &identities,
        dependencies: &state.dependencies,
        dependency_objects: &state.objects,
        configuration: &configuration,
        imported_crates: &imported_crates,
        builtin_object,
        roots: &roots,
        function_summary: &function_summary,
    };
    let codegen = lower_and_compile_native(
        &codegen_ctx,
        specialization_inputs,
        demand_cache,
        demand_inputs.as_ref(),
        &mut timings,
    )?;
    if kind == CrateType::Bin && !mode.checked_only {
        finish_executable(&codegen_ctx, codegen, macro_freshness, &mut timings)?;
    } else {
        finish_library(
            &codegen_ctx,
            codegen,
            macro_freshness,
            checked_dependencies,
            body_observed_inputs,
        )?;
    }
    if libraries.cache.is_some() {
        save_warnings(output, &warnings);
    }
    if options.timings {
        let (read, indexed) =
            shared_chunks.unwrap_or_else(|| mir.deferred_functions.chunk_counts());
        if indexed != 0 {
            eprintln!("dependency function chunks read {read}/{indexed}");
        }
    }
    if let Some(cache) = body_cache {
        cache.finish().save(&mut hir);
    }
    // Large dependency graphs leave independent HIR, MIR and type tables to
    // release. Use a reserved slot once the output no longer borrows them.
    if mode.workers > 1 && state.dependencies.len() >= 32 {
        std::thread::scope(|scope| {
            let _ = std::thread::Builder::new().spawn_scoped(scope, move || {
                drop((mir, typed, loaded));
            });
            drop((hir, state.db));
        });
    }
    Ok(true)
}

fn cache_specializations(
    options: BuildOptions,
    kind: CrateType,
    libraries: ExternalLibraries<'_>,
) -> bool {
    kind == CrateType::Bin
        && libraries.dependency_files.is_some()
        && libraries.cache.is_some()
        && flux_metadata::builtins::has_staged_libraries()
        && supports_dependency_specializations(options)
}

pub fn supports_dependency_specializations(options: BuildOptions) -> bool {
    cfg!(all(target_arch = "aarch64", target_os = "macos"))
        && options.optimize
        && !options.fast_build
        && !options.optimize_build_script
        && options.panic_strategy == flux_mir::PanicStrategy::Abort
        && native_cutoff_enabled()
}

fn large_specialization_graph(state: &DependencyState) -> bool {
    // Small graphs are cheaper to complete directly. Larger graphs can
    // provide many requirements from exports the link will discard.
    state.required_instances.len() >= 4096
}

/// Completes the concrete Rust requirements of the checked library graph.
pub fn prepare_library_specializations(
    library: &Path,
    files: &[&Path],
    artifacts: &semantic::FreshArtifacts,
    options: BuildOptions,
    executable: Option<&Path>,
) -> Option<specialization_object::Specializations> {
    flux_metadata::builtins::select_for_strategy(options.panic_strategy).ok()?;
    let _strategy = flux_metadata::builtins::strategy_scope(options.panic_strategy).ok()?;
    if !flux_metadata::builtins::has_staged_libraries() {
        return None;
    }
    flux_metadata::builtins::activate_selected().ok()?;
    let mut timings =
        crate::build::Timings::new(options.timings, "library specializations elapsed");
    let dependencies = timings.time("specialization dependency artifacts", || {
        let known = semantic::embedded_hashes().ok()?;
        semantic::DependencyInputs::resolve(
            &[library.to_owned()],
            &known,
            Some(files),
            Some(artifacts),
            semantic::ArchiveRead::Full,
        )
        .ok()
    })?;
    if !dependencies.all_linkable(None) {
        return None;
    }
    let checksums = dependencies.checksums();
    let cache = timings.time("library specialization cache read", || {
        specialization_object::Cache::open(library, &checksums, None)
    })?;
    let mut object = if cache.needs_build() {
        if let Some(output) = executable
            && specialization_object::Cache::open_demand(output, &checksums)
                .is_some_and(|cache| !cache.needs_build())
        {
            // The executable can try its graph-matched object directly.
            return None;
        }
        let mut state = timings
            .time("specialization dependency IR", || {
                semantic::DependencyState::new()?.load_inputs(
                    &dependencies,
                    false,
                    !cfg!(debug_assertions),
                    true,
                )
            })
            .ok()?;
        // The executable selects what it needs from a large graph.
        if large_specialization_graph(&state) {
            return None;
        }
        let native = native_function_symbols(&state.objects).ok()?;
        let (loaded, mut imported) = prepare_semantics(&mut state).ok()?;
        let hashes: Vec<_> = state
            .dependencies
            .iter()
            .map(|d| (d.krate, d.hash))
            .collect();
        let crates: Vec<_> = state
            .dependencies
            .iter()
            .filter_map(|d| {
                (state.items.module_of(d.krate).into_raw() >= state.items.core.modules)
                    .then_some(d.krate)
            })
            .collect();
        if options.timings {
            eprintln!("Preparing native specializations for {}", library.display());
        }
        cache.prepare(
            Some((state.items, &loaded, &mut imported)),
            &native,
            None,
            flux_codegen::Compilation {
                kind: flux_codegen::OutputKind::DependencySpecializations,
                crate_hashes: &hashes,
                imported: &crates,
                builtin_object: flux_metadata::builtins::active()
                    .is_some_and(|suite| suite.use_object(true)),
                required_functions: &[],
                required_instances: &[],
            },
            (
                flux_codegen::Target::host()?,
                options.object_options(),
                library_units(options).ok()?,
            ),
            &mut timings,
        )?
    } else {
        // The cached object already carries the exact validated graph key.
        cache.into_object()?
    };
    object.publish(library, &mut timings);
    Some(object)
}

/// Compiles an executable's own object, linked with its dependencies'
/// objects. A large one is split into units so an edit rebuilds only the
/// units it reaches.
fn compile_executable_object(
    module: &mut flux_codegen::LoweredCrate,
    target: flux_codegen::Target,
    output: &Path,
    options: BuildOptions,
    timings: &mut crate::build::Timings,
) -> Result<crate::backend_units::ObjectsWithFiles, String> {
    let program = crate::backend_units::Program::Executable;
    let units = program.units(options.codegen_units)?;
    if !crate::backend_units::splits(module, program, units)? {
        return Ok((
            vec![compile_object(module, target, options, timings)?],
            None,
        ));
    }
    timings.time("backend units (parallel inclusive)", || {
        crate::backend_units::compile_program_files(
            module,
            units,
            program,
            "0",
            target,
            output,
            options.object_options(),
            options.timings,
        )
    })
}

/// Whether other crates can compile their own copy of `function`'s body: a
/// generic, `#[inline]` or `const` function's.
/// A program's key, its environment, and the identity of each function body
/// the environment does not cover.
type ProgramBodies<'a> = (
    [u8; 32],
    [u8; 32],
    Box<dyn Fn(flux_hir::FunctionId) -> Option<[u8; 32]> + Sync + 'a>,
);

/// What lets a whole program reuse the instances of its last build in this
/// process. The environment covers the compiler, the configuration, every
/// dependency's published hash and this crate's hash against those. A body
/// outside a dependency's interface is identified by that crate's content.
fn program_reuse<'a>(
    items: &'a flux_hir::ItemTree,
    output: &Path,
    own: flux_hir::CrateId,
    own_indices: &flux_hir::flib::CrateIndices,
    dependencies: &[semantic::Dependency],
    configuration: &[u8],
    identities: &[(flux_hir::CrateId, [u8; 32])],
) -> Result<ProgramBodies<'a>, String> {
    let own_hash =
        semantic::crate_hash_with_indices(items, own, own_indices, dependencies, configuration)?;
    let mut e = Encoder::new();
    let encode = |result: Result<(), flux_hir::flib::Error>| result.map_err(|e| e.to_string());
    encode("flux-program-reuse-v1".encode(&mut e))?;
    encode(
        flux_metadata::flib::compiler_identity()?
            .as_slice()
            .encode(&mut e),
    )?;
    let builtins = flux_metadata::builtins::payload_checksum();
    encode(builtins.as_ref().map(|hash| hash.as_slice()).encode(&mut e))?;
    encode(configuration.encode(&mut e))?;
    for dependency in dependencies {
        encode(dependency.krate.0.encode(&mut e))?;
        encode(dependency.hash.as_slice().encode(&mut e))?;
    }
    encode(own_hash.as_slice().encode(&mut e))?;
    for (krate, identity) in identities {
        encode(krate.0.encode(&mut e))?;
        encode(identity.as_slice().encode(&mut e))?;
    }
    let environment = flux_metadata::flib::digest(&e.into_bytes());
    let program = flux_metadata::flib::digest(output.as_os_str().as_encoded_bytes());
    let mut contents = vec![None; items.crates.len()];
    for dependency in dependencies {
        contents[dependency.krate.0 as usize] = Some(dependency.content);
    }
    contents[own.0 as usize] = Some(flux_codegen::COVERED);
    let core = items.core.functions;
    let bodies = move |function: flux_hir::FunctionId| {
        // The compiler identity and the built-in suite cover `core`, and the
        // interface hashes cover generic and inline bodies.
        if function.into_raw() < core || instantiated(items, function) {
            return Some(flux_codegen::COVERED);
        }
        let krate = items.modules[items.functions[function].loc.module].krate;
        contents.get(krate.0 as usize).copied().flatten()
    };
    Ok((program, environment, Box::new(bodies)))
}

fn instantiated(items: &flux_hir::ItemTree, function: flux_hir::FunctionId) -> bool {
    let data = &items.functions[function];
    data.is_const
        || matches!(
            data.inline,
            Some(flux_hir::InlineHint::Hint | flux_hir::InlineHint::Always)
        )
        || !data.generics.is_empty()
        || matches!(data.owner, Some(flux_hir::Owner::Trait(_)))
        || items
            .owner_generics(data.owner)
            .is_some_and(|generics| !generics.is_empty())
}

fn library_units(options: BuildOptions) -> Result<std::num::NonZeroUsize, String> {
    crate::backend_units::Program::Library.units(options.codegen_units)
}

fn compile_object(
    module: &mut flux_codegen::LoweredCrate,
    target: flux_codegen::Target,
    options: BuildOptions,
    timings: &mut crate::build::Timings,
) -> Result<Vec<u8>, String> {
    let result = if options.timings {
        let mut backend = flux_codegen::ObjectTimings::default();
        let result = timings.time("backend (inclusive)", || {
            flux_codegen::compile_lowered_object(
                module,
                target,
                options.object_options(),
                Some(&mut backend),
            )
        });
        for (name, duration) in [
            ("  backend verify", backend.verify),
            ("  backend optimize", backend.optimize),
            ("  backend native codegen", backend.codegen),
            ("  backend assemble", backend.assemble),
        ] {
            if let Some(duration) = duration {
                timings.record(name, duration);
            }
        }
        result
    } else {
        flux_codegen::compile_lowered_object(module, target, options.object_options(), None)
    };
    result.map_err(|e| e.to_string())
}

struct ExecutableLink<'a> {
    output: &'a Path,
    target: flux_codegen::Target,
    name: &'a str,
    options: BuildOptions,
    native: &'a flux_codegen::NativeLink,
    dependencies: &'a [(std::path::PathBuf, Vec<u8>)],
    objects: &'a [Vec<u8>],
    specialization: Option<&'a [u8]>,
}

type LinkedExecutable = (
    Vec<String>,
    flux_codegen::NativeLinkInputs,
    Option<crate::native_link::Snapshot>,
);

struct DemandSpecialization<'a> {
    cache: specialization_object::Cache,
    dependencies: &'a semantic::DependencyInputs,
    compilation: flux_codegen::Compilation<'a>,
    codegen: (
        &'a flux_hir::Hir,
        &'a flux_ty::TypedFile,
        &'a flux_mir::FileMir,
    ),
}

fn specialize_on_demand(
    demand: DemandSpecialization<'_>,
    link: ExecutableLink<'_>,
    timings: &mut crate::build::Timings,
) -> Result<LinkedExecutable, String> {
    let native = native_function_symbols(link.dependencies)?;
    let calls = undefined_symbols(link.dependencies.iter().map(|(_, bytes)| bytes.as_slice()))?;
    let calls = calls
        .iter()
        .filter_map(|name| name.strip_prefix('_'))
        .map(str::to_owned)
        .collect();
    let (hir, typed, mir) = demand.codegen;
    let lower = |symbols: &HashSet<String>| {
        flux_codegen::lower_native_object(
            hir,
            typed,
            mir,
            flux_codegen::Compilation {
                required_instances: &[],
                ..demand.compilation
            },
            flux_codegen::NativeDefinitions {
                dependencies: &native,
                specializations: Some(symbols),
                specialization_roots: None,
            },
            link.options.object_options().optimization,
            None,
        )
        .map_err(|_| String::from("cannot lower executable"))
    };
    // The first executable object exposes dependency calls and their native
    // reachability. Never publish or execute a probe image.
    let mut scout = timings.time("specialization probe lowering", || lower(&calls))?;
    let (scout, _) =
        compile_executable_object(&mut scout, link.target, link.output, link.options, timings)?;
    let probe_link = ExecutableLink {
        objects: &scout,
        ..link
    };
    let names = timings.time("specialization probe link", || {
        with_executable_inputs(&probe_link, |inputs| {
            probe_specialization_imports(inputs, probe_link.native)
        })
    })?;
    if names.is_empty() {
        return link_executable(probe_link, timings);
    }
    let mut state = timings.time("demand specialization dependency IR", || {
        DependencyState::new()?.load_inputs(
            demand.dependencies,
            false,
            !cfg!(debug_assertions),
            false,
        )
    })?;
    let (loaded, mut imported) = prepare_semantics(&mut state)?;
    let hashes = demand.compilation.crate_hashes;
    let mut specialized = demand
        .cache
        .prepare(
            Some((state.items, &loaded, &mut imported)),
            &native,
            Some(&names),
            flux_codegen::Compilation {
                kind: flux_codegen::OutputKind::DependencySpecializations,
                crate_hashes: &hashes[..hashes.len() - 1],
                required_functions: &[],
                ..demand.compilation
            },
            (
                link.target,
                link.options.object_options(),
                library_units(link.options)?,
            ),
            timings,
        )
        .ok_or("cannot lower required dependency specializations")?;
    let mut module = timings.time("mono + keel lowering", || lower(&specialized.symbols))?;
    let (objects, _) =
        compile_executable_object(&mut module, link.target, link.output, link.options, timings)?;
    let result = link_executable(
        ExecutableLink {
            objects: &objects,
            specialization: Some(specialized.bytes()),
            ..link
        },
        timings,
    )?;
    specialized.publish(&specialization_object::demand_path(link.output), timings);
    Ok(result)
}

fn undefined_symbols<'a>(
    objects: impl Iterator<Item = &'a [u8]>,
) -> Result<HashSet<String>, String> {
    use object::{Object, ObjectSymbol};

    let mut undefined = HashSet::new();
    for bytes in objects {
        let object = object::File::parse(bytes).map_err(|error| error.to_string())?;
        undefined.extend(
            object
                .symbols()
                .filter(|symbol| symbol.is_undefined())
                .filter_map(|symbol| symbol.name().ok())
                .map(str::to_owned),
        );
    }
    Ok(undefined)
}

fn probe_specialization_imports(
    inputs: &[flux_codegen::ObjectInput<'_>],
    native: &flux_codegen::NativeLink,
) -> Result<HashSet<String>, String> {
    use object::Object;
    const CANDIDATE_LIBRARY: &str = "/flux-specialization-probe.dylib";

    let names = undefined_symbols(inputs.iter().map(|input| input.bytes))?;
    let bytes =
        flux_codegen::probe_specialization_imports(inputs, native, CANDIDATE_LIBRARY, &names)
            .map_err(|error| error.to_string())?;
    let image = object::File::parse(bytes.as_slice()).map_err(|error| error.to_string())?;
    let imports = image.imports().map_err(|error| error.to_string())?;
    Ok(imports
        .iter()
        .filter(|import| import.library() == CANDIDATE_LIBRARY.as_bytes())
        .filter_map(|import| std::str::from_utf8(import.name()).ok()?.strip_prefix('_'))
        .map(str::to_owned)
        .collect())
}

fn with_executable_inputs<T>(
    link: &ExecutableLink<'_>,
    f: impl FnOnce(&[flux_codegen::ObjectInput<'_>]) -> T,
) -> T {
    let names: Vec<_> = (0..link.objects.len())
        .map(|index| format!("{}-{index}", link.name))
        .collect();
    let mut inputs: Vec<_> = link
        .objects
        .iter()
        .zip(&names)
        .map(|(bytes, name)| flux_codegen::ObjectInput { name, bytes })
        .collect();
    let builtins = flux_metadata::builtins::link_object(link.options.optimized());
    if let Some(bytes) = builtins.as_deref() {
        inputs.push(flux_codegen::ObjectInput {
            name: "flux-builtins",
            bytes,
        });
    }
    let names: Vec<_> = link
        .dependencies
        .iter()
        .map(|(path, _)| path.to_string_lossy())
        .collect();
    inputs.extend(
        link.dependencies
            .iter()
            .zip(&names)
            .map(|((_, bytes), name)| flux_codegen::ObjectInput { name, bytes }),
    );
    if let Some(payload) = link.specialization {
        // The payload was checked when its cache entry was opened.
        let objects = flux_metadata::flib::unpack_objects(payload).unwrap_or_default();
        inputs.extend(objects.into_iter().map(|bytes| flux_codegen::ObjectInput {
            name: "flux-dependency-specializations",
            bytes,
        }));
    }
    f(&inputs)
}

/// The native inputs of a finished link, when resolving them again after
/// linking finds the same files. A changing archive or search result must not
/// authorize reuse of a link made from earlier inputs.
fn stable_native(
    native: &flux_codegen::NativeLink,
    consumed: &flux_codegen::NativeLinkInputs,
    before: Option<crate::native_link::Snapshot>,
) -> Option<crate::native_link::Snapshot> {
    let after = crate::native_link::Snapshot::capture(native).ok()?;
    (before.as_ref() == Some(&after) && after.matches_consumed(consumed)).then_some(after)
}

/// What linking an unoptimized executable again needs, or `None` when its
/// own objects cannot be read back.
fn relink_inputs(
    output: &Path,
    files: Option<Vec<crate::backend_units::ObjectFile>>,
    objects: Option<&[Vec<u8>]>,
    dependencies: &[(std::path::PathBuf, Vec<u8>)],
    libraries: &[flux_hir::NativeLibrary],
    symbols: [u8; 32],
) -> Option<crate::artifact_cache::Relink> {
    let objects = match files {
        Some(files) => files,
        None => {
            // A single object has no unit cache, so keep a copy.
            let [object] = objects? else { return None };
            let mut path = output.as_os_str().to_owned();
            path.push(".relink.o");
            let path = std::path::PathBuf::from(path);
            flux_metadata::flib::write_atomic(&path, object).ok()?;
            vec![(path, *blake3::hash(object).as_bytes())]
        }
    };
    // Each artifact's objects are adjacent.
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for (path, _) in dependencies {
        if paths.last() != Some(path) {
            paths.push(path.clone());
        }
    }
    Some(crate::artifact_cache::Relink {
        objects,
        dependencies: paths,
        libraries: libraries
            .iter()
            .map(|library| {
                let kind = match library.kind {
                    flux_hir::NativeKind::Dylib => 0,
                    flux_hir::NativeKind::Static => 1,
                    flux_hir::NativeKind::Framework => 2,
                };
                (library.name.as_str().to_owned(), kind)
            })
            .collect(),
        symbols,
    })
}

/// The functions dependency objects define, and a hash of every global
/// symbol they define or need. An executable's own objects define the generic
/// instances its dependencies need and import the ones they define.
fn dependency_symbols(
    objects: &[(std::path::PathBuf, Vec<u8>)],
) -> Result<(std::collections::HashSet<String>, [u8; 32]), String> {
    use object::{Object, ObjectSymbol};

    let mut functions = std::collections::HashSet::new();
    let mut defined = Vec::new();
    let mut needed = Vec::new();
    for (path, bytes) in objects {
        let object = object::File::parse(bytes.as_slice()).map_err(|error| {
            format!(
                "cannot read native symbols from {}: {error}",
                path.display()
            )
        })?;
        for symbol in object.symbols().filter(|symbol| !symbol.is_local()) {
            let Ok(name) = symbol.name() else { continue };
            let name = if object.format() == object::BinaryFormat::MachO {
                name.strip_prefix('_').unwrap_or(name)
            } else {
                name
            };
            if symbol.is_undefined() {
                needed.push(name);
            } else {
                if symbol.is_definition() && symbol.kind() == object::SymbolKind::Text {
                    functions.insert(name.to_owned());
                }
                defined.push(name);
            }
        }
    }
    let mut hash = blake3::Hasher::new();
    for names in [&mut defined, &mut needed] {
        names.sort_unstable();
        names.dedup();
        hash.update(&(names.len() as u64).to_le_bytes());
        for name in names.iter() {
            hash.update(&(name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
        }
    }
    Ok((functions, *hash.finalize().as_bytes()))
}

/// Links an unoptimized executable again from its cached objects when only
/// its dependencies' code changed. Its own objects depend on its sources and
/// configuration, the hashes its dependencies publish, and the symbols their
/// objects define, so they stay valid while all of those match.
pub fn relink_executable(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
    artifacts: &crate::semantic::FreshArtifacts,
) -> Result<bool, String> {
    if options.optimized() || whole_program_native(native) {
        return Ok(false);
    }
    let (config, dependencies, published) = freshness_configuration(
        input,
        options,
        libraries,
        CrateType::Bin,
        native,
        false,
        artifacts,
    )?;
    let Some((snapshot, relink)) = crate::artifact_cache::relinkable(
        output,
        &config,
        &dependencies,
        published,
        input.environment.as_ref(),
    )?
    else {
        return Ok(false);
    };
    let _strategy = flux_metadata::builtins::strategy_scope(options.panic_strategy)?;
    let mut timings = crate::build::Timings::new(options.timings, "relink scoped elapsed");
    let mut objects = Vec::with_capacity(relink.objects.len());
    for (path, hash) in &relink.objects {
        match std::fs::read(path) {
            Ok(bytes) if blake3::hash(&bytes).as_bytes() == hash => objects.push(bytes),
            _ => return Ok(false),
        }
    }
    // Only artifacts of the current dependency graph, whose contents the
    // snapshot now names.
    let current: std::collections::HashSet<&Path> = libraries
        .externs
        .iter()
        .map(|(_, path)| path.as_path())
        .chain(libraries.dependency_files.into_iter().flatten().copied())
        .collect();
    let mut linked = Vec::new();
    for path in &relink.dependencies {
        if !current.contains(path.as_path()) {
            return Ok(false);
        }
        let bytes =
            std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let index = flux_metadata::flib::ArchiveIndex::decode(&bytes).map_err(|e| e.to_string())?;
        let Some(object) = index.object(&bytes) else {
            return Ok(false);
        };
        for object in flux_metadata::flib::unpack_objects(object).map_err(|e| e.to_string())? {
            linked.push((path.clone(), object.to_vec()));
        }
    }
    if dependency_symbols(&linked)?.1 != relink.symbols {
        return Ok(false);
    }
    let mut effective_native = options.native_link(native);
    for (name, kind) in &relink.libraries {
        let kind = match kind {
            0 => flux_hir::NativeKind::Dylib,
            1 => flux_hir::NativeKind::Static,
            2 => flux_hir::NativeKind::Framework,
            _ => return Ok(false),
        };
        effective_native.add_library(flux_hir::NativeLibrary {
            name: flux_intern::Symbol::intern(name),
            kind,
        });
    }
    let (warnings, consumed, before) = link_executable(
        ExecutableLink {
            output,
            target: flux_codegen::Target::host().ok_or("unsupported host target")?,
            name: &input.name,
            options,
            native: &effective_native,
            dependencies: &linked,
            objects: &objects,
            specialization: None,
        },
        &mut timings,
    )?;
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    // A relinked output has no crate hash to reuse after expansion.
    crate::artifact_cache::record(
        output,
        Some(&snapshot),
        [0; 32],
        stable_native(&effective_native, &consumed, before),
        Some(relink),
    )?;
    Ok(true)
}

fn link_executable(
    link: ExecutableLink<'_>,
    timings: &mut crate::build::Timings,
) -> Result<LinkedExecutable, String> {
    let native_before = crate::native_link::Snapshot::capture(link.native).ok();
    if link.options.jit {
        let interpreter = std::env::current_exe().map_err(|e| e.to_string())?;
        timings.time("jit image", || {
            with_executable_inputs(&link, |inputs| {
                flux_codegen::jit::write_image(inputs, link.native, &interpreter, link.output)
            })
        })?;
        return Ok((Vec::new(), Default::default(), native_before));
    }
    let (warnings, consumed_native) = timings
        .time("link", || {
            with_executable_inputs(&link, |inputs| {
                flux_codegen::link_objects_with_inputs(
                    inputs,
                    link.target,
                    link.output,
                    link.native,
                )
            })
        })
        .map_err(|e| e.to_string())?;
    Ok((warnings, consumed_native, native_before))
}

fn prepare_semantics(
    state: &mut DependencyState,
) -> Result<(flux_ty::flib::LoadedTypes, ImportedMir), String> {
    Ok((prepare_types(state)?, prepare_mir(state)?))
}

fn prepare_types(state: &mut DependencyState) -> Result<flux_ty::flib::LoadedTypes, String> {
    let loaded_metadata: Vec<_> = state
        .dependencies
        .iter()
        .filter(|d| {
            state.items.has_artifact_builtins()
                || state.items.crates[d.krate.0 as usize].root.into_raw()
                    >= state.items.core.modules
        })
        .map(|d| flux_ty::flib::LoadedCrate {
            krate: d.krate,
            hash: d.hash,
            indices: &d.indices,
        })
        .collect();
    flux_ty::flib::LoadedTypes::from_metadata(
        &state.items,
        std::mem::take(&mut state.sigs),
        &loaded_metadata,
    )
    .map_err(|e| e.to_string())
}

fn prepare_mir(state: &mut DependencyState) -> Result<ImportedMir, String> {
    if let Some(suite) = flux_metadata::builtins::active() {
        ImportedMir::with_builtin_prefix(
            &state.items,
            std::mem::take(&mut state.mir),
            suite.mir.clone(),
        )
    } else {
        ImportedMir::new(std::mem::take(&mut state.mir), state.items.counts())
    }
    .and_then(|provider| {
        provider.with_required_instances(std::mem::take(&mut state.required_instances))
    })
    .map(|provider| provider.with_function_summaries(std::mem::take(&mut state.function_summaries)))
    .map_err(|e| e.to_string())
}

// The trial and its separate-link control share the same library objects.
fn experimental_native_mode() -> Option<std::ffi::OsString> {
    std::env::var_os("FLUX_EXPERIMENTAL_NATIVE_LINK")
}

/// The manifest, name and version of the package that `input` belongs to.
fn package(input: &SourceInput) -> Option<String> {
    if let Some((manifest, name, version)) = &input.package_identity {
        return Some(format!("{}\n{name}\n{version:?}", manifest.display()));
    }
    let environment = input.environment.as_ref()?;
    let variable = |name| environment.get(name);
    Some(format!(
        "{}\n{}\n{}",
        variable("CARGO_MANIFEST_DIR")?,
        variable("CARGO_PKG_NAME")?,
        variable("CARGO_PKG_VERSION")?
    ))
}

/// Names each crate so that source edits keep the name. Built-in crates
/// already have such identities, and a crate without a package keeps its
/// content hash.
pub(crate) fn crate_identities(
    items: &flux_hir::ItemTree,
    hashes: &[(flux_hir::CrateId, [u8; 32])],
) -> Result<Vec<(flux_hir::CrateId, [u8; 32])>, String> {
    let mut seen = std::collections::HashSet::new();
    hashes
        .iter()
        .map(|&(krate, hash)| {
            let data = &items.crates[krate.0 as usize];
            let Some(package) = &data.package else {
                return Ok((krate, hash));
            };
            let root = &items.modules[data.root];
            let path = &items
                .files
                .get(&root.file)
                .ok_or("missing crate root source identity")?
                .path;
            let mut e = Encoder::new();
            "flux-crate-identity-v1"
                .encode(&mut e)
                .and_then(|()| package.encode(&mut e))
                .and_then(|()| path.encode(&mut e))
                .and_then(|()| data.name.encode(&mut e))
                .and_then(|()| data.edition.encode(&mut e))
                .and_then(|()| data.cfg.as_deref().encode(&mut e))
                .map_err(|e| e.to_string())?;
            let identity = flux_metadata::flib::digest(&e.into_bytes());
            // Their types would have the same `TypeId`s.
            if !seen.insert(identity) {
                return Err(format!(
                    "cannot link two builds of package crate `{}`",
                    data.name
                ));
            }
            Ok((krate, identity))
        })
        .collect()
}

fn native_cutoff_enabled() -> bool {
    experimental_native_mode().is_none_or(|mode| mode != "separate")
}

pub fn whole_program_native(native: &flux_codegen::NativeLink) -> bool {
    *native != Default::default()
        && !experimental_native_mode().is_some_and(|mode| mode == "separate" || mode == "cutoff")
}

fn backend_units(
    options: BuildOptions,
    kind: CrateType,
    whole_program: bool,
) -> Result<std::num::NonZeroUsize, String> {
    if whole_program {
        crate::backend_units::Program::Whole.units(options.codegen_units)
    } else {
        crate::backend_units::count(kind == CrateType::Bin && options.fast_build)
    }
}

fn native_function_symbols(
    objects: &[(std::path::PathBuf, Vec<u8>)],
) -> Result<std::collections::HashSet<String>, String> {
    use object::{Object, ObjectSymbol};

    let mut defined = std::collections::HashSet::new();
    for (path, bytes) in objects {
        let object = object::File::parse(bytes.as_slice()).map_err(|error| {
            format!(
                "cannot read native symbols from {}: {error}",
                path.display()
            )
        })?;
        for symbol in object.symbols().filter(|symbol| {
            symbol.is_definition()
                && !symbol.is_local()
                && symbol.kind() == object::SymbolKind::Text
        }) {
            let Ok(name) = symbol.name() else { continue };
            let name = if object.format() == object::BinaryFormat::MachO {
                name.strip_prefix('_').unwrap_or(name)
            } else {
                name
            };
            defined.insert(name.to_owned());
        }
    }
    Ok(defined)
}

fn configuration(
    input: &SourceInput,
    options: BuildOptions,
    kind: CrateType,
    capability: Capability,
    aliases: &[(String, [u8; 32])],
    native: &flux_codegen::NativeLink,
    macro_freshness: MacroFreshness,
) -> Result<Vec<u8>, String> {
    let whole_program =
        kind == CrateType::Bin && capability == Capability::Object && whole_program_native(native);
    // A checked crate links nothing, and its freshness check does not know
    // the native link request.
    let unlinked = flux_codegen::NativeLink::default();
    let native = if capability == Capability::Metadata {
        &unlinked
    } else {
        native
    };
    let effective_native = options.native_link(native);
    let native = &effective_native;
    let mut e = Encoder::new();
    let encode = |result: Result<(), flux_hir::flib::Error>| result.map_err(|e| e.to_string());
    encode("FLIB-REQUEST-v2".encode(&mut e))?;
    encode((macro_freshness == MacroFreshness::Cargo).encode(&mut e))?;
    encode(input.file.encode(&mut e))?;
    encode(input.name.encode(&mut e))?;
    encode(input.package_identity.encode(&mut e))?;
    encode(input.edition.encode(&mut e))?;
    encode(input.compilation_dir.encode(&mut e))?;
    encode(
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .encode(&mut e),
    )?;
    encode(input.cfg.names.encode(&mut e))?;
    encode(input.cfg.values.encode(&mut e))?;
    encode(input.environment.encode(&mut e))?;
    encode(input.host_macros.is_some().encode(&mut e))?;
    if let Some(exports) = &input.host_macros {
        encode((exports.len() as u32).encode(&mut e))?;
        for export in exports {
            encode(export.name.encode(&mut e))?;
            encode(export.kind.encode(&mut e))?;
            encode(export.helpers.encode(&mut e))?;
            let descriptor = export
                .expander
                .flib_descriptor()
                .ok_or("procedural macro host has no artifact descriptor")?;
            encode(descriptor.encode(&mut e))?;
        }
    }

    let builtin_object =
        flux_metadata::builtins::object_hash(options.optimized()).map(<[u8]>::to_vec);
    encode(builtin_object.encode(&mut e))?;
    encode(
        crate::native_link::Request::from(native)
            .configuration()?
            .encode(&mut e),
    )?;
    encode(whole_program.encode(&mut e))?;
    encode(options.optimize.encode(&mut e))?;
    encode(options.fast_build.encode(&mut e))?;
    encode(options.optimize_build_script.encode(&mut e))?;
    encode(
        backend_units(options, kind, whole_program)?
            .get()
            .encode(&mut e),
    )?;
    encode(options.debug_assertions().encode(&mut e))?;
    encode(options.panic_strategy.encode(&mut e))?;
    // Libraries are the same either way.
    encode((kind == CrateType::Bin && options.jit).encode(&mut e))?;
    encode(
        options
            .codegen_units
            .map(|units| units.get() as u64)
            .encode(&mut e),
    )?;
    encode(
        match kind {
            CrateType::Bin => 0u8,
            CrateType::Lib => 1u8,
        }
        .encode(&mut e),
    )?;
    encode(
        match capability {
            Capability::Metadata => 0u8,
            Capability::Object => 1u8,
        }
        .encode(&mut e),
    )?;
    let target = flux_codegen::Target::host().ok_or("unsupported flux artifact target")?;
    encode(target.triple().encode(&mut e))?;
    let mut aliases: Vec<_> = aliases
        .iter()
        .map(|(name, hash)| (name, hash.to_vec()))
        .collect();
    aliases.sort();
    encode(aliases.encode(&mut e))?;
    if kind == CrateType::Bin
        && !whole_program
        && !aliases.is_empty()
        && crate::backend_units::count(options.fast_build)?.get() == 1
        && native_cutoff_enabled()
    {
        encode("native-cutoff-v1".encode(&mut e))?;
    }
    Ok(e.into_bytes())
}

/// Checks the exact source/configuration/dependency snapshot before reusing a package artifact.
pub fn is_fresh(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    externs: &[(String, std::path::PathBuf)],
) -> Result<bool, String> {
    is_fresh_with_capability(
        input,
        output,
        options,
        ExternalLibraries {
            externs,
            dependency_files: None,
            cache: None,
        },
        CrateType::Lib,
        false,
        &Default::default(),
    )
}

/// Checks a library, or a checked executable's metadata-only record.
pub fn is_fresh_with_capability(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    kind: CrateType,
    metadata_only: bool,
    artifacts: &crate::semantic::FreshArtifacts,
) -> Result<bool, String> {
    let Ok(artifact) = artifacts.read(output) else {
        return Ok(false);
    };
    let (config, dependencies, _) = freshness_configuration(
        input,
        options,
        libraries,
        kind,
        &Default::default(),
        metadata_only,
        artifacts,
    )?;
    artifact.is_fresh(
        &config,
        &dependencies,
        input.environment.as_ref(),
        if metadata_only {
            Capability::Metadata
        } else {
            Capability::Object
        },
    )
}

/// Checks an executable against its exact compiler, configuration, inputs and dependencies.
pub fn is_binary_fresh(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
    artifacts: &crate::semantic::FreshArtifacts,
) -> Result<bool, String> {
    let (config, dependencies, _) = freshness_configuration(
        input,
        options,
        libraries,
        CrateType::Bin,
        native,
        false,
        artifacts,
    )?;
    crate::artifact_cache::is_fresh(output, &config, &dependencies, input.environment.as_ref())
}

/// A crate's freshness configuration, its dependency hashes, and how many
/// leading ones are published hashes rather than contents.
type FreshnessInputs = (Vec<u8>, Vec<[u8; 32]>, usize);

fn freshness_configuration(
    input: &SourceInput,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    kind: CrateType,
    native: &flux_codegen::NativeLink,
    metadata_only: bool,
    artifacts: &crate::semantic::FreshArtifacts,
) -> Result<FreshnessInputs, String> {
    options.validate()?;
    let _strategy = flux_metadata::builtins::strategy_scope(options.panic_strategy)?;
    let mut dependencies = crate::semantic::embedded_hashes()?;
    let externs = libraries.externs;
    let paths: Vec<_> = externs.iter().map(|(_, path)| path.clone()).collect();
    let identities = artifacts.dependencies(&paths, &dependencies, libraries.dependency_files)?;
    // An executable links its dependencies' code, which can change while
    // their interfaces stay the same.
    let contents = (kind == CrateType::Bin && !metadata_only).then(|| {
        let mut contents = dependencies.clone();
        contents.extend(identities.contents);
        contents
    });
    dependencies.extend(identities.ordered);
    let published = dependencies.len();
    dependencies.extend(contents.into_iter().flatten());
    let aliases: Vec<_> = externs
        .iter()
        .zip(identities.explicit)
        .map(|((alias, _), hash)| (alias.clone(), hash))
        .collect();
    let config = configuration(
        input,
        options,
        kind,
        if metadata_only {
            Capability::Metadata
        } else {
            Capability::Object
        },
        &aliases,
        native,
        libraries.macro_freshness(),
    )?;
    Ok((config, dependencies, published))
}

#[cfg(test)]
mod tests {
    #[test]
    fn automatic_unwind_linking_does_not_hide_whole_program_configuration() {
        let input = super::SourceInput::standalone(std::path::Path::new("input.rs"), "input");
        let options = super::BuildOptions {
            optimize: false,
            fast_build: false,
            optimize_build_script: false,
            timings: false,
            debug_assertions: None,
            panic_strategy: flux_syntax::PanicStrategy::Unwind,
            codegen_units: None,
            jit: false,
        };
        let native = flux_codegen::NativeLink::default();
        let explicit = options.native_link(&native);
        assert_eq!(options.native_link(&native), options.native_link(&explicit));
        let key = |native| {
            super::configuration(
                &input,
                options,
                super::CrateType::Bin,
                super::Capability::Object,
                &[],
                native,
                super::MacroFreshness::Reexpand,
            )
            .unwrap()
        };
        assert_ne!(key(&native), key(&explicit));
    }
}
