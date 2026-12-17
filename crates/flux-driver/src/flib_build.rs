//! Driver for explicit Fluxlib compilation.

use crate::build::SourceInput;
use crate::flib::freshness::{MacroFreshness, Snapshot};
use crate::flib::semantic::Capability;
use crate::flib::semantic::{
    self, CheckedCrate, DependencyState, crate_hash_with_indices, write_checked_with_indices,
};
use crate::{BuildOptions, CrateType};
use flux_hir::flib::{Encode, Encoder};
use flux_metadata::diagnostics::report_all;
use flux_mir::imported::ImportedMir;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod addition_relink;
mod entry_probe;
pub mod unused_exports;

#[path = "check_bodies.rs"]
mod check_bodies;

#[path = "check_dependencies.rs"]
pub(crate) mod check_dependencies;

#[path = "check_delta.rs"]
mod check_delta;

#[path = "relink_symbols.rs"]
mod relink_symbols;
pub use relink_symbols::PrefetchedRelink;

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
            stale_source: false,
            unpublished_snapshot: None,
            checked_artifact: None,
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

static PARSES: std::sync::LazyLock<flux_hir::SourceParseCache> = std::sync::LazyLock::new(|| {
    if std::env::var_os("FLUX_EXPERIMENT_INDEX_SOURCE_BODIES").is_some() {
        flux_hir::SourceParseCache::with_body_index()
    } else {
        flux_hir::SourceParseCache::default()
    }
});

/// Clears all process-wide check and warning caches owned by `flib_build`.
pub(crate) fn clear_caches() {
    check_bodies::clear();
    check_dependencies::clear();
    check_delta::clear();
    entry_probe::clear();
    unused_exports::clear();
    addition_relink::clear();
    if let Some(parses) = std::sync::LazyLock::get(&PARSES) {
        parses.clear();
    }
    specialization_object::clear_cache();
    relink_symbols::clear_cache();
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
        std::fs::write(path, warnings)
    };
}

pub fn replay_warnings(output: &Path) {
    if let Some(warnings) = warnings_for_replay(output) {
        eprint!("{warnings}");
    }
}

pub fn warnings_for_replay(output: &Path) -> Option<String> {
    first_report(output)
        .then(|| std::fs::read_to_string(warnings_path(output)).ok())
        .flatten()
}

pub enum PipelineMetadata<'a> {
    Encoded(&'a [u8]),
    StagedArchive(&'a Path),
}

pub type PublishMetadata<'a> = dyn Fn(PipelineMetadata<'_>) -> Result<(), String> + 'a;

pub struct ArtifactOutput<'a> {
    pub path: &'a Path,
    pub pipeline: Option<PipelinedLibrary<'a>>,
    pub specializations: Option<specialization_object::Specializations>,
    pub check: bool,
    /// Published checked-build sources already prove a rebuild is needed.
    pub stale_source: bool,
    /// Return the inputs of a successful library check or compilation without
    /// replacing an archive that still belongs to the last published graph.
    pub unpublished_snapshot: Option<&'a mut Option<Snapshot>>,
    pub checked_artifact: Option<CheckedArtifact<'a>>,
}

/// The corresponding request and artifact paths from an earlier check.
pub struct CheckedArtifact<'a> {
    pub path: &'a Path,
    pub externs: &'a [(String, PathBuf)],
    pub files: Vec<&'a Path>,
    pub fingerprints: &'a semantic::CheckedFingerprints,
}

/// The build owns this staging directory and publishes its archives only
/// after the remaining native compilation succeeds.
pub struct PipelinedLibrary<'a> {
    pub directory: &'a Path,
    pub output: &'a Path,
    pub publish: Option<&'a PublishMetadata<'a>>,
    /// Uses ordinary file sync for a staged dependency built inside the daemon.
    pub sync_cache: bool,
    /// Compiles for a single link while the published library stays in place.
    pub transient: bool,
    pub projected_root: Option<ProjectedRoot<'a>>,
}

pub struct ProjectedRoot<'a> {
    pub source: &'a str,
    /// Digest of the actual source on disk, including the checked addition.
    pub physical: [u8; 32],
    pub result: &'a mut Option<ProjectedLibrary>,
}

pub struct ProjectedLibrary {
    pub sources: Snapshot,
    pub namespace: [u8; 32],
    pub objects: Vec<Vec<u8>>,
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
    CheckedForLink {
        imports: Arc<ImportedMir>,
        retain: bool,
    },
    Cached(
        Arc<flux_ty::flib::LoadedTypes>,
        check_dependencies::RetainedImports,
    ),
    Load(check_dependencies::Key, check_dependencies::Retention),
}

mod dependencies;
mod native;
mod publication;
mod shared_instances;
use dependencies::{CompileMode, LoadedDependencies, load_dependency_stage};
use semantic::{ArchiveRead, Recheck};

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

fn configure_root_source(
    state: &mut DependencyState,
    input: &SourceInput,
    options: BuildOptions,
    projected_source: Option<&str>,
) -> Result<flux_hir::FileId, String> {
    let root = if let Some(exports) = &input.host_macros {
        state
            .db
            .add_proc_macro_crate(input.file.clone(), exports.clone())
    } else if let Some(source) = projected_source {
        state
            .db
            .add_with_edition(&input.file, source, input.edition)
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

fn load_deferred_semantics(
    dependencies: &[semantic::Dependency],
    objects: &mut Vec<(PathBuf, semantic::ObjectBytes)>,
    inputs: semantic::DependencyInputs,
    dependency_counts: flux_hir::ItemCounts,
    mode: &CompileMode,
    timings: &mut crate::build::Timings,
) -> Result<(flux_ty::flib::LoadedTypes, DependencyMir), String> {
    let CompileMode {
        defer_functions,
        defer_closures,
        link_dependency_objects,
        ..
    } = *mode;
    // Use the same immutable archives and loading order. Their HIR gets the
    // same IDs on the fresh built-in prefix. Keep the source HIR and its
    // already executed macro calls rather than collecting the source again.
    let mut checked = timings.time("deferred dependency IR", || {
        let state = DependencyState::new()?;
        if defer_closures {
            state.load_deferred_inputs(&inputs, false, defer_functions, None)
        } else {
            state.load_inputs(
                &inputs,
                false,
                defer_functions,
                link_dependency_objects,
                None,
            )
        }
    })?;
    if checked.items.counts() != dependency_counts || checked.dependencies != dependencies {
        return Err("dependency mappings changed while loading deferred IR".into());
    }
    let (loaded, imported) = prepare_semantics(&mut checked)?;
    *objects = checked.objects;
    Ok((loaded, DependencyMir::Owned(Box::new(imported))))
}
pub fn compile_native_pipelined(
    input: &SourceInput,
    ArtifactOutput {
        path: output,
        mut pipeline,
        specializations,
        check,
        stale_source,
        unpublished_snapshot,
        checked_artifact,
    }: ArtifactOutput<'_>,
    options: BuildOptions,
    kind: CrateType,
    metadata_only: bool,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
) -> Result<bool, String> {
    debug_assert!(pipeline.is_none() || (kind == CrateType::Lib && !metadata_only));
    let projection = pipeline
        .as_ref()
        .and_then(|stage| stage.projected_root.as_ref());
    debug_assert!(projection.is_none() || pipeline.as_ref().is_some_and(|stage| stage.transient));
    let projecting = projection.is_some();
    let projected_source = projection.map(|root| root.source);
    options.validate()?;
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy)?;
    let mode = CompileMode::new(
        input,
        output,
        options,
        kind,
        metadata_only,
        check,
        libraries,
        native,
    )?;
    let CompileMode {
        checked_only,
        whole_program,
        link_dependency_objects,
        capability,
        defer_functions,
        defer_link_closures,
        workers,
        units,
        retain_native_dependencies,
        retain_checked_build,
        keep_shared,
        retain_shared,
        ..
    } = mode;
    let native_ahead = (kind == CrateType::Bin && !metadata_only && !checked_only)
        .then(|| crate::native_link::Ahead::start(&options.native_link(native)))
        .flatten();
    // A daemon keeps the summaries of its programs in memory.
    let stored_summaries = (whole_program
        && units.get() > 1
        && !options.optimized()
        && !crate::session::daemon_serving()
        && crate::backend_units::SummaryMode::requested()?
            != crate::backend_units::SummaryMode::Off)
        .then(|| crate::backend_units::StoredSummaries::read_ahead(output));
    let independent_libraries = kind == CrateType::Lib
        && !options.optimized()
        && input.host_macros.is_none()
        && unpublished_snapshot.is_none()
        && !pipeline.as_ref().is_some_and(|stage| stage.transient)
        && libraries.dependency_files.is_some()
        && libraries.cache.is_some()
        && crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES").is_some()
        && package(input).is_some();
    let reuse_archives = independent_libraries
        && std::env::var_os("FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES").is_some()
        && (metadata_only || stable_library_symbols(input, options, kind, capability));
    if reuse_archives
        && !stale_source
        && libraries
            .cache
            .is_some_and(|cache| !cache.independent.is_empty())
        && output.is_file()
    {
        let request = unused_exports::archive::Request {
            input,
            options,
            libraries,
            native,
            output,
            metadata_only,
        };
        let destination = pipeline.as_ref().map_or(output, |stage| stage.output);
        let mut timings = crate::build::Timings::new(options.timings, "archive reuse elapsed");
        if let Some(result) = timings.time("verify and rebind library archive", || {
            request.publish(destination)
        }) {
            result?;
            if options.timings {
                eprintln!("reused independent library {} from archive", input.name);
            }
            if !input.immutable_source {
                replay_warnings(output);
            }
            return Ok(true);
        }
    }
    let mut timings = crate::build::Timings::new(options.timings, "compile scoped elapsed");
    let parses = (crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_WARM_PARSE").is_some())
    .then(|| &*PARSES);
    // Reads the crate's own files while its dependencies load.
    let sources = (input.host_macros.is_none() && projected_source.is_none())
        .then(|| flux_hir::ReadAhead::start([(input.file.clone(), input.edition)], parses))
        .flatten();
    let LoadedDependencies {
        mut state,
        deferred,
        mut checked_dependencies,
        checked_identities,
        all_linkable,
        recheck,
        prior_content,
        specialization_checksums,
        demand_inputs,
        shared_inputs,
        shared_prefix,
        check_dependencies,
        body_checksums,
        delta_checksum,
        checked_source,
        deferred_probe,
    } = load_dependency_stage(
        input,
        output,
        pipeline.as_ref().map(|stage| stage.directory),
        &mode,
        libraries,
        stale_source,
        unpublished_snapshot.is_none(),
        projected_source,
        checked_artifact.as_ref(),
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
    if capability == Capability::Object && !whole_program && !all_linkable {
        return Err("a dependency Fluxlib has no native object".into());
    }
    let kept_checksums = (shared_inputs.as_deref()).and_then(shared_instances::checksums);
    let object_checksums = if keep_shared {
        kept_checksums.as_deref()
    } else {
        specialization_checksums.as_deref()
    };
    let mut specialization_cache = object_checksums.and_then(|checksums| {
        timings.time("dependency specialization cache read", || {
            specialization_object::Cache::open(
                output,
                checksums,
                specializations,
                options,
                retain_shared,
            )
        })
    });
    let mut demand_cache = demand_inputs.as_ref().and_then(|_| {
        specialization_cache
            .as_ref()
            .filter(|cache| cache.needs_build())?;
        let checksums = specialization_checksums.as_deref()?;
        timings.time("demand specialization cache read", || {
            specialization_object::Cache::open_demand(
                output,
                checksums,
                options,
                retain_native_dependencies,
            )
        })
    });
    let live_instances_only = large_specialization_graph(&state);
    let shared_cache = (specialization_cache.as_ref())
        .is_some_and(|cache| keep_shared && cache.needs_build())
        .then(|| specialization_cache.take())
        .flatten();
    // The instances are lowered from a graph of their own. Load it beside
    // the compile of this crate.
    let shared_graph = (shared_cache.is_some() && !checked_only)
        .then_some(shared_inputs.as_ref())
        .flatten()
        .map(|inputs| {
            shared_instances::Graph::start(
                inputs,
                shared_prefix,
                options.panic_strategy,
                defer_link_closures,
            )
        });
    let dependency_items = (demand_cache.is_none()
        && specialization_cache
            .as_ref()
            .is_some_and(specialization_object::Cache::needs_build))
    .then(|| state.items.clone());
    let dependencies::PreparedSemantics {
        semantic_inputs,
        dependency_ordinals,
        dependency_native_symbols,
    } = dependencies::prepare_eager_semantics(
        &mut state,
        check_dependencies,
        deferred.is_some(),
        demand_inputs.as_ref(),
        specialization_checksums.as_deref(),
        &mode,
        &mut timings,
    )?;
    let dependency_counts = state.items.counts();
    let immutable = is_immutable(input, &state.dependencies);
    if let Some(parses) = parses {
        state.db.cache_source_parses(parses);
    }
    state.db.read_ahead(sources);
    let root = configure_root_source(&mut state, input, options, projected_source)?;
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
    if options.timings && state.db.reused_source_parses() != 0 {
        eprintln!(
            "reused {} source parses for {}",
            state.db.reused_source_parses(),
            input.name
        );
    }
    let macro_freshness = libraries.macro_freshness();
    let configuration = configuration(
        input,
        options,
        kind,
        capability,
        &aliases,
        native,
        macro_freshness,
    )?;
    let own_indices = crate::flib::time("source ownership indices", || {
        flux_hir::flib::CrateIndices::collect(&collected.items, own)
    });
    let reused_library = |hash, minimum| {
        !stale_source
            && prior_content.is_none_or(|prior| prior == hash)
            && semantic::reusable_library(
                output,
                &checked_dependencies,
                checked_identities,
                libraries.cache,
                ArchiveRead::Full,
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
        if kind == CrateType::Bin && !checked_only {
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
    let pre_lower_hash = if recheck == Recheck::Collect && !collected.has_errors() {
        let source = semantic::source_hash(
            &collected.items,
            own,
            &own_indices,
            &hash_dependencies,
            &configuration,
            None,
        )?;
        if reused_library(source.hash, Recheck::Collect)
            && state.db.syntax_errors().is_empty()
            && crate::identifiers::diagnostics(&state.db).is_empty()
        {
            eprintln!("Reused {} after expansion", input.name);
            if !input.immutable_source {
                replay_warnings(output);
            }
            return Ok(true);
        }
        Some(source)
    } else {
        None
    };
    let hir_workers = if std::env::var_os("FLUX_EXPERIMENT_PARALLEL_HIR").is_some() {
        workers
    } else {
        1
    };
    let body_settings = (options.debug_assertions(), options.panic_strategy);
    let retain_declarations = retain_checked_build
        || (!metadata_only
            && kind == CrateType::Lib
            && !options.optimized()
            && std::env::var_os("FLUX_EXPERIMENT_CHECKED_DECLARATIONS").is_some());
    let prepared = crate::flib::time("function context before lowering", || {
        if std::env::var_os("FLUX_EXPERIMENT_REUSE_LOWERED_BODIES").is_none()
            || collected.has_errors()
        {
            return None;
        }
        let (_, DependencyMir::Shared(imported)) = semantic_inputs.as_ref()? else {
            return None;
        };
        let inputs = collected.items.crates[own.0 as usize]
            .with_tracked_inputs(|trace| trace.macro_outputs.is_empty().then(|| trace.clone()))?;
        let context = check_bodies::BodyContext::new(
            &collected.items,
            own,
            &own_indices,
            &state.dependencies,
            body_settings,
            body_checksums.as_deref()?,
            retain_declarations,
        )?;
        Some((
            context,
            std::sync::Arc::downgrade(imported),
            inputs,
            collected.items.loaded_extern_count(),
        ))
    });
    let (mut hir, reused_bodies) = timings.time("hir body lowering", || {
        if let Some((context, imports, _, _)) = &prepared {
            context.lower(collected, &state.db, hir_workers, &input.file, imports)
        } else {
            (collected.lower_with_workers(&state.db, hir_workers), 0)
        }
    });
    if options.timings && reused_bodies != 0 {
        eprintln!(
            "reused {reused_bodies} lowered function bodies for {}",
            input.name
        );
    }
    // Every macro of this crate has run. Its hosts write their replies and
    // remove their directories as they end. The process may exit before it
    // drops the item tree, so they do not wait for that.
    crate::flib::time("end macro hosts", || hir.items.end_macro_hosts(own));
    let body_observed_inputs =
        hir.items.crates[own.0 as usize].observation_count() != observation_count;
    // Falling back here also prevents a build with body-side observations
    // from publishing lowered bodies for a later request to reuse.
    let prepared = prepared.and_then(|(context, imports, inputs, externs)| {
        (!body_observed_inputs
            && hir.items.loaded_extern_count() == externs
            && hir.items.crates[own.0 as usize].with_tracked_inputs(|trace| *trace == inputs))
        .then_some((context, imports))
    });
    let source_hash = match pre_lower_hash {
        Some(hash) if !body_observed_inputs => hash,
        _ => crate::flib::time("exact crate identity", || {
            semantic::source_hash(
                &hir.items,
                own,
                &own_indices,
                &hash_dependencies,
                &configuration,
                None,
            )
        })?,
    };
    let hash = source_hash.hash;
    let mut effective_native = options.native_link(native);
    for library in &hir.items.native_libraries {
        effective_native.add_library(*library);
    }
    // Lowering has already executed host macros and recorded their actual
    // tokens, hygiene and observations in `hash`. Do not bypass current errors.
    let mut errors = crate::flib::time("source diagnostics", || {
        let mut errors = state.db.syntax_errors();
        errors.extend(crate::identifiers::diagnostics(&state.db));
        errors.extend(hir.diagnostics.iter().cloned());
        errors
    });
    if errors.is_empty() {
        let reusable = if kind == CrateType::Bin && !checked_only {
            crate::artifact_cache::is_semantically_fresh(output, hash, &effective_native)
        } else {
            reused_library(hash, recheck.min(Recheck::LowerBodies))
        };
        if reusable {
            eprintln!("Reused {} after expansion", input.name);
            if !input.immutable_source {
                replay_warnings(output);
            }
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
    let identities = crate::flib::time("stable crate identities", || {
        crate_identities(&hir.items, &hashes)
    })?;
    loaded.signatures().type_ids.set_crate_hashes(&identities);
    let own_identity = identities.last().expect("the crate itself is listed").1;
    let native_namespace =
        stable_library_symbols(input, options, kind, capability).then_some(own_identity);
    let mut symbol_hashes: Vec<_> = state
        .dependencies
        .iter()
        .map(semantic::Dependency::native_identity)
        .collect();
    let share_builtin_templates = kind == CrateType::Lib
        && defer_functions
        && crate::builtins::active().is_some_and(|suite| suite.use_object(options.optimized()));
    let mut imported = match imported {
        DependencyMir::Owned(imported) if share_builtin_templates => {
            DependencyMir::Owned(Box::new(imported.share_builtin_templates()))
        }
        imported => imported,
    };
    let mut body_cache = body_checksums.as_deref().and_then(|checksums| {
        timings.time("function inference cache setup", || {
            let declarations = if retain_declarations
                && let DependencyMir::Shared(imports) = &imported
                && let Some(&(krate, identity)) = identities.last()
                && krate == own
            {
                Some((identity, std::sync::Arc::downgrade(imports)))
            } else {
                None
            };
            check_bodies::Cache::new(
                &hir,
                own,
                &own_indices,
                &state.dependencies,
                check_bodies::Inputs {
                    dependency_checksums: checksums,
                    settings: body_settings,
                    source: &input.file,
                    declarations,
                },
                prepared,
            )
        })
    });
    let build_configuration = retain_checked_build.then(|| crate::flib::digest(&configuration));
    let mut saved = if errors.is_empty() {
        build_configuration.and_then(|key| {
            timings.time("checked build reuse", || {
                body_cache.as_mut()?.reuse_build(key, imported.as_ref())
            })
        })
    } else {
        None
    };
    if projecting && saved.is_none() {
        return Ok(false);
    }
    let roots = if let Some(roots) = saved.as_mut().and_then(|saved| saved.imported_roots.take()) {
        if options.timings {
            eprintln!("reused imported call targets for {}", input.name);
        }
        roots
    } else if saved.is_some()
        && kind == CrateType::Lib
        && matches!(&imported, DependencyMir::Shared(_))
        && std::env::var_os("FLUX_EXPERIMENT_SKIP_RECHECKED_ROOTS").is_some()
    {
        // The retained library already has its checked dependency roots.
        // Only a full check or an executable consumes this root list.
        if options.timings {
            eprintln!("used retained imported call targets for {}", input.name);
        }
        flux_mir::imported::RequiredRoots::default()
    } else {
        timings.time("imported call targets", || {
            imported
                .as_ref()
                .required_functions(&hir.items, loaded.signatures())
        })
    };
    let mut warnings = String::new();
    let typed;
    // Inference and the body checks borrow more slots while others are idle.
    let front_end_workers = crate::backend_workers::limit().get();
    let mut previous_sections = semantic::PriorSections::default();
    let mut previous_interface = None;
    let mut native_root_edit = None;
    let edited_source = saved
        .as_ref()
        .map(|saved| hir.items.functions[saved.function].loc.file);
    let mut export_change = None;
    let mut independent_objects = None;
    let mut object_requirements = Vec::new();
    let independent = if independent_libraries
        && saved.is_none()
        && errors.is_empty()
        && package_dependencies(&hir.items, &state.dependencies)
        && let Some(cache) = libraries.cache
        && output.is_file()
    {
        timings.time("independent library verification", || {
            let library = unused_exports::Library {
                cache,
                content: hash,
                input,
                options,
                capability,
                output,
                items: &hir.items,
                indices: &own_indices,
                dependencies: &state.dependencies,
                aliases: &aliases,
                namespace: native_namespace,
                configuration: &configuration,
            };
            match library.verify()? {
                unused_exports::Proof::Producer(change) => {
                    export_change = Some((cache, change));
                    None
                }
                unused_exports::Proof::Independent(change, old) => {
                    let (typed, mir, requirements) = old
                        .checked_crate_mir(
                            &hir.items,
                            &own_indices,
                            &state.dependencies,
                            loaded.signatures(),
                            options.panic_strategy,
                        )
                        .ok()?;
                    if !metadata_only {
                        independent_objects = Some(
                            old.native_objects()
                                .ok()?
                                .into_iter()
                                .map(|object| object.as_ref().to_vec())
                                .collect::<Vec<_>>(),
                        );
                        object_requirements = requirements;
                    }
                    if options.timings {
                        eprintln!("reused independent library {}", input.name);
                    }
                    export_change = Some((cache, change));
                    Some((typed, mir, output, old.manifest.content))
                }
            }
        })
    } else {
        None
    };
    let promoted = if independent.is_some() {
        independent
    } else if saved.is_none()
        && errors.is_empty()
        && package(input).is_some()
        && package_dependencies(&hir.items, &state.dependencies)
        && let Some(source) = checked_source.or_else(|| {
            if !deferred_probe {
                return None;
            }
            self::checked_source(
                input,
                options,
                kind,
                libraries.cache,
                checked_artifact.as_ref()?,
                demand_inputs.as_ref()?,
            )
        })
    {
        timings.time("reuse checked semantics", || {
            if !source.artifact.matches_checked_source(
                &hir.items,
                &own_indices,
                &source.configuration,
                &source.dependencies,
            ) {
                return None;
            }
            if hir.items.crates[own.0 as usize].expanded_host_macros() {
                // A host macro can change a private body without changing
                // the inputs it reports or the declarations it expands.
                let dependencies: Vec<_> = state
                    .dependencies
                    .iter()
                    .zip(&source.dependencies)
                    .map(|(native, &hash)| semantic::Dependency {
                        hash,
                        ..native.clone()
                    })
                    .collect();
                let expanded = crate_hash_with_indices(
                    &hir.items,
                    own,
                    &own_indices,
                    &dependencies,
                    &source.configuration,
                )
                .ok()?;
                if expanded != source.artifact.manifest.content {
                    return None;
                }
            }
            source
                .artifact
                .checked_crate_mir(
                    &hir.items,
                    &own_indices,
                    &state.dependencies,
                    loaded.signatures(),
                    options.panic_strategy,
                )
                .ok()
                .map(|(typed, mir, _)| (typed, mir, source.path, source.artifact.manifest.content))
        })
    } else {
        None
    };
    let promoted_mir = promoted.is_some();
    let archive_mir = promoted_mir || saved.as_ref().is_some_and(|build| build.archive_mir);
    let (local_mir, assembled, mut library_edit) = if let Some(saved) = saved {
        if options.timings {
            eprintln!("reused checked crate for {}", input.name);
        }
        typed = saved.typed;
        previous_sections = saved.sections;
        previous_interface = saved.interface;
        native_root_edit = saved
            .native_edit
            .map(|(roots, old)| (roots, saved.function, old));
        (saved.mir, true, saved.edit)
    } else if let Some((checked, mir, path, content)) = promoted {
        typed = checked;
        if !input.immutable_source
            && let Ok(previous) = std::fs::read_to_string(warnings_path(path))
        {
            warnings = previous;
        }
        if kind != CrateType::Bin
            || !warnings.is_empty()
            || hir.items.crates[own.0 as usize].expanded_host_macros()
            || !check_delta::retained_clean_archive(path, content)
            || !body_cache
                .as_mut()
                .is_some_and(check_bodies::Cache::retain_promoted_arguments)
        {
            body_cache = None;
        }
        (mir, false, None)
    } else {
        typed = timings.time("types (includes const evaluation)", || {
            flux_mir::check_file_from_with_workers(
                &hir,
                &loaded,
                imported.as_ref(),
                &roots.functions,
                body_cache
                    .as_mut()
                    .map(|cache| cache as &mut dyn flux_ty::FunctionInference),
                front_end_workers,
            )
        });
        if options.timings
            && let Some(cache) = &body_cache
        {
            if cache.reused_signatures() {
                eprintln!("reused resolved source signatures for {}", input.name);
            }
            eprintln!(
                "reused {} function inference results for {}",
                cache.reused(),
                input.name
            );
        }
        if let Some(error) = imported.as_ref().mir().deferred_error() {
            return Err(error.to_string());
        }
        errors.extend(typed.diagnostics.iter().cloned());
        let mut report_warnings = |new: &[_]| {
            if !input.immutable_source {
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
        let mir_key = body_cache.as_ref().and_then(|cache| {
            timings.time("checked MIR cache setup", || cache.mir_key(&typed.sigs))
        });
        let reused_mir = std::cell::Cell::new(0);
        let lookup = |id| {
            let body = body_cache.as_ref()?.reuse_mir(mir_key.as_ref()?, id)?;
            reused_mir.set(reused_mir.get() + 1);
            Some(body)
        };
        let local_mir = timings.time("mir build + checks", || {
            flux_mir::build_local_file_reusing(
                &hir,
                &typed,
                imported.as_ref(),
                &roots.functions,
                options.panic_strategy,
                front_end_workers,
                mir_key.as_ref().map(|_| &lookup as &dyn Fn(_) -> _),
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
        if retain_checked_build
            && std::env::var_os("FLUX_EXPERIMENT_RELEASE_STALE_BUILD").is_some()
            && body_cache
                .as_ref()
                .is_some_and(|cache| cache.release_stale_build(output))
            && options.timings
        {
            eprintln!("released incompatible checked build for {}", input.name);
        }
        if let (Some(cache), Some(key)) = (&mut body_cache, mir_key) {
            if options.timings {
                eprintln!(
                    "reused {} checked MIR bodies for {}",
                    reused_mir.get(),
                    input.name
                );
            }
            timings.time("checked MIR cache update", || {
                cache.retain_mir(key, &local_mir)
            });
        }
        (local_mir, false, None)
    };
    let (mut body_cache, mut archive_ids) = body_cache.map(check_bodies::Cache::finish).unzip();
    let target = flux_codegen::Target::host().ok_or("unsupported host target")?;
    let imported_crates: Vec<_> = if whole_program {
        Vec::new()
    } else {
        loaded_hashes.iter().map(|&(krate, _)| krate).collect()
    };
    let builtin_object =
        crate::builtins::active().is_some_and(|suite| suite.use_object(options.optimized()));
    let specialization_inputs = specialization_cache
        .filter(|_| demand_cache.is_none())
        .filter(|_| keep_shared || !roots.instances.is_empty())
        .and_then(|cache| {
            let inputs = match &mut imported {
                DependencyMir::Owned(imported) => {
                    dependency_items.map(|items| (items, &loaded, imported.as_mut()))
                }
                DependencyMir::Shared(_) => None,
            };
            let native = timings
                .time("native dependency symbols", || {
                    native_function_symbols(&state.objects)
                })
                .ok()?;
            let object = cache.prepare(
                inputs,
                &native,
                output,
                flux_codegen::Compilation {
                    kind: flux_codegen::OutputKind::DependencySpecializations,
                    crate_hashes: &symbol_hashes,
                    imported: &imported_crates,
                    builtin_object,
                    required_functions: &[],
                    required_instances: &[],
                    defer_shared: false,
                },
                (
                    target,
                    options.object_options(),
                    library_units(options).ok()?,
                ),
                &mut timings,
            )?;
            Some((Arc::new(native), object))
        })
        .or_else(|| {
            let object = demand_cache.as_mut()?.take_object()?;
            let native = timings.time("native dependency symbols", || {
                if let Some(symbols) = dependency_native_symbols
                    .as_deref()
                    .and_then(|slot| slot.get())
                {
                    return Some(symbols.clone());
                }
                let symbols = Arc::new(native_function_symbols(&state.objects).ok()?);
                // The retained native graph keys every archive's verified
                // object digest. This request has validated those bytes again.
                if let Some(slot) = &dependency_native_symbols {
                    let bytes = symbols.capacity() * size_of::<String>()
                        + symbols.iter().map(String::capacity).sum::<usize>();
                    if bytes <= 8 * 1024 * 1024 {
                        let _ = slot.set(symbols.clone());
                    }
                }
                Some(symbols)
            })?;
            Some((native, object))
        });
    if let Some(error) = imported.as_ref().mir().deferred_error() {
        return Err(error.to_string());
    }
    if metadata_only && let Some(snapshot) = unpublished_snapshot {
        let dependency_hashes: Vec<_> = state.dependencies.iter().map(|d| d.hash).collect();
        *snapshot = Snapshot::capture_with_indices(
            &hir.items,
            own,
            &own_indices,
            &configuration,
            &dependency_hashes,
            macro_freshness,
        )?;
        return Ok(true);
    }
    let delta_imported = match &imported {
        DependencyMir::Shared(imported) if delta_checksum.is_some() => Some(imported.clone()),
        _ => None,
    };
    if options.timings {
        let (decoded, groups) = imported.as_ref().mir().deferred_closure_group_counts();
        if groups > 0 {
            eprintln!("dependency closure groups read {decoded}/{groups}");
        }
    }
    let (mut mir, mut dependency_chunks) = match imported {
        _ if assembled => (local_mir, None),
        DependencyMir::Owned(imported) if promoted_mir => {
            (imported.share_builtin_templates().finish(local_mir), None)
        }
        DependencyMir::Owned(imported) => (imported.finish(local_mir), None),
        DependencyMir::Shared(imported) if !metadata_only => (
            imported.finish_retained(local_mir, share_builtin_templates || promoted_mir),
            None,
        ),
        // A check writes only this crate's MIR. Imported templates stay in
        // the snapshot and have already been used by the checker.
        DependencyMir::Shared(imported) => (
            local_mir,
            options.timings.then(|| dependency_reads(imported.mir())),
        ),
    };
    mir.inline_builtins(flux_metadata::builtins::inlines_functions(
        options.optimized(),
    ));
    // Dependents read only a library's interface, so an edit that keeps it
    // lets them be reused. An optimized object file also holds copies of its
    // dependencies' bodies.
    let separate_interface = kind == CrateType::Lib
        && unpublished_snapshot.is_none()
        && (metadata_only || !options.optimized())
        && input.host_macros.is_none()
        && hir.items.crates[own.0 as usize].package.is_some();
    // Dependents of a library that has no object file make none either.
    let dependents = match check || metadata_only {
        true => semantic::Dependents::Check,
        false => semantic::Dependents::Compile,
    };
    let mut own_indices = own_indices;
    if separate_interface && !immutable {
        let checked = CheckedCrate {
            items: &hir.items,
            sigs: &typed.sigs,
            mir: &mir,
            krate: own,
            hash,
            content: hash,
            dependencies: &state.dependencies,
            immutable,
            object: None,
            required_instances: &[],
            freshness: None,
        };
        let mut ids = match archive_ids.take() {
            Some(ids) => ids,
            None => semantic::artifact_ids(&own_indices, own, &state.dependencies)?,
        };
        if dependents == semantic::Dependents::Check {
            ids.refuse_hidden(state.dependencies.iter().map(|dep| &dep.indices));
        }
        archive_ids = Some(ids.clone());
        own_indices.hidden = timings.time("items that dependents reach", || {
            crate::visible_items::hidden_rows(&checked, &own_indices, ids)
        })?;
    }
    let retain_interface = separate_interface
        && build_configuration.is_some()
        && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_INTERFACE_REUSE").is_some();
    let retain_mir_groups = build_configuration.is_some()
        && body_cache.is_some()
        && std::env::var_os("FLUX_EXPERIMENT_MIR_GROUPS").is_some();
    let reused_interface = retain_interface && previous_interface.is_some();
    let function_summary = std::sync::OnceLock::new();
    let mut pipeline_sections = None;
    let interface = if let Some(interface) = previous_interface.filter(|_| retain_interface) {
        if options.timings {
            eprintln!("reused library interface for {}", input.name);
        }
        Some(interface)
    } else if separate_interface {
        let mut checked = CheckedCrate {
            items: &hir.items,
            sigs: &typed.sigs,
            mir: &mir,
            krate: own,
            hash,
            content: hash,
            dependencies: &state.dependencies,
            immutable,
            object: None,
            required_instances: &[],
            freshness: None,
        };
        if !metadata_only && native_namespace.is_some() && unused_exports::specialization_guard() {
            unused_exports::remember_producer(&checked, &own_indices);
        }
        let track_positions =
            retain_interface && std::env::var_os("FLUX_EXPERIMENT_RELOCATED_INTERFACE").is_some();
        let ids = match archive_ids.take() {
            Some(ids) => ids,
            None => semantic::artifact_ids(&own_indices, own, &state.dependencies)?,
        };
        let interface_hash = |checked: &CheckedCrate<'_>, ids| {
            semantic::interface_hash(
                checked,
                (&own_indices, ids),
                &configuration,
                &function_summary,
                |function| instantiated(&hir.items, function),
                dependents,
                track_positions,
            )
        };
        // A library that only writes metadata has nothing left to make but
        // its archive, of which just the first section names this hash.
        let interface = if metadata_only && object_requirements.is_empty() && !retain_mir_groups {
            timings.time("interface hash and archive sections", || {
                let (sections, interface) = flux_hir::workers::join(
                    || {
                        semantic::encode_checked_sections(
                            &checked,
                            &own_indices,
                            &function_summary,
                            Default::default(),
                            false,
                            native_namespace,
                            Some(ids.clone()),
                        )
                    },
                    || {
                        flux_hir::workers::join(
                            || interface_hash(&checked, ids.clone()),
                            || {
                                // Only an unoptimized executable that compiles
                                // its libraries compares their items.
                                let named = !check
                                    && !options.optimized()
                                    && hir.items.crates[own.0 as usize].package.is_some();
                                named.then(|| {
                                    crate::flib::time("items by name", || {
                                        crate::crate_rows::collect(
                                            &checked,
                                            &own_indices,
                                            ids.clone(),
                                            &identities,
                                        )
                                    })
                                })
                            },
                        )
                    },
                );
                let (interface, rows) = interface;
                let interface = interface?;
                let mut sections = sections?;
                match rows {
                    Some(Ok(rows)) => sections.set_rows(&rows),
                    Some(Err(error)) if options.timings => {
                        eprintln!("no items by name for {}: {error}", input.name);
                    }
                    _ => {}
                }
                checked.hash = interface.hash;
                sections.publish_as(&checked)?;
                pipeline_sections = Some(sections);
                Ok::<_, String>(interface)
            })?
        } else {
            timings.time("interface hash", || interface_hash(&checked, ids.clone()))?
        };
        archive_ids = Some(ids);
        Some(interface)
    } else {
        None
    };
    let published = interface.as_ref().map_or(hash, |interface| interface.hash);
    if let Some((cache, change)) = export_change {
        cache.independent.record(published, change);
    }
    let builtin_checksum = crate::builtins::payload_checksum();
    let library_reachability = if kind == CrateType::Lib
        && !metadata_only
        && !options.optimized()
        && defer_functions
        && mir.shared_builtin_mir().is_some()
        && let Some(builtins) = &builtin_checksum
        && crate::session::daemon_serving()
        && input.host_macros.is_none()
        && hir.items.crates[own.0 as usize].package.is_some()
        && (checked_identities != 0 || loaded_hashes.is_empty())
        && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_ROOTS").is_some()
    {
        Some(flux_codegen::LibraryReachability {
            interface: published,
            // With no external crates the archive checksum list is empty.
            // The staged suite still supplies the exact imported MIR.
            dependencies: if checked_identities == 0 {
                builtins
            } else {
                &checked_dependencies[checked_identities..]
            },
            indices: &own_indices,
            ordinals: crate::builtins::native_ordinals(),
            reuse_collection: std::env::var_os("FLUX_EXPERIMENT_LIBRARY_COLLECTION").is_some(),
            retain_code: retain_checked_build
                && body_cache.is_some()
                && std::env::var_os("FLUX_EXPERIMENT_LIBRARY_IR_REUSE").is_some(),
        })
    } else {
        None
    };
    let mut delta = None;
    let mut metadata_published = false;
    let stream_archive = std::env::var_os("FLUX_EXPERIMENT_STREAM_LIBRARY_ARCHIVE").is_some();
    let mut retained_sections = publication::RetainedSections::default();
    let mut library_code = None;
    let mut native_roots = None;
    let mut linked = None;
    let mut demand_objects = None;
    // Set when an executable's own objects can be linked again later.
    let mut own_files = None;
    let mut imported_symbols = None;
    let mut kept = None;
    let object = if metadata_only {
        None
    } else if let Some(objects) = independent_objects {
        Some(objects)
    } else {
        // An intermediate library emits definitions reachable from its own
        // interface. The final executable loads the complete artifact graph
        // and supplies the outstanding requirements of every dependency.
        let (codegen_roots, required_instances) = if kind == CrateType::Bin {
            let functions: Vec<_> = roots
                .functions
                .iter()
                .copied()
                .filter(|function| !whole_program || function.into_raw() < hir.items.core.functions)
                .collect();
            (functions, roots.instances.as_ref())
        } else {
            (Vec::new(), &[][..])
        };
        // Whole-program lowering retains its ownership and cross-crate inlining.
        let partitioned_program = whole_program && !builtin_object && units.get() > 1;
        // Executable-local names can always use the crate's stable identity.
        // A stable library records its namespace so consumers use the same one.
        symbol_hashes.push((
            own,
            if kind == CrateType::Bin {
                own_identity
            } else {
                native_namespace.unwrap_or(published)
            },
        ));
        let compilation = (!whole_program || builtin_object).then(|| flux_codegen::Compilation {
            kind: match kind {
                CrateType::Lib => flux_codegen::OutputKind::Library(own),
                CrateType::Bin => flux_codegen::OutputKind::Executable,
            },
            crate_hashes: &symbol_hashes,
            imported: &imported_crates,
            required_functions: &codegen_roots,
            required_instances,
            builtin_object,
            defer_shared: defers_shared_instances(input, options, kind, capability),
        });
        let mut outgrown = false;
        if let Some((native_symbols, mut specializations)) = specialization_inputs {
            let result = (|| {
                let mut compilation =
                    compilation.expect("separate executable uses checked dependencies");
                let roots;
                if (keep_shared || demand_cache.is_some()) && !options.optimized() {
                    roots =
                        executable_roots(compilation.required_functions, hir.items.core.functions);
                    compilation.required_functions = &roots;
                }
                let edit = library_edit.take();
                let isolate =
                    if build_configuration.is_some() && crate::artifact_cache::early_root_split() {
                        // A new call can invalidate the old placement even when
                        // the checked edit still identifies exactly one function.
                        native_root_edit.as_ref().map(|(_, id, _)| *id).or_else(|| {
                            check_delta::edited_function(checked_artifact.as_ref()?.path, &hir)
                        })
                    } else {
                        None
                    };
                let lower = |parts: Option<&mut flux_codegen::LoweringTimings>| {
                    flux_codegen::lower_native_object_with_ordinals(
                        &hir,
                        &typed,
                        &mir,
                        flux_codegen::Compilation {
                            required_instances: &[],
                            ..compilation
                        },
                        (
                            flux_codegen::NativeDefinitions {
                                dependencies: &native_symbols,
                                specializations: Some(specializations.symbols()),
                                specialization_roots: None,
                                shared: if keep_shared {
                                    flux_codegen::SharedDefinitions::Kept
                                } else {
                                    flux_codegen::SharedDefinitions::Compile
                                },
                                edited: None,
                                visit_native: false,
                            },
                            dependency_ordinals.as_deref(),
                            build_configuration.map(|_| flux_codegen::NativeRootReuse {
                                revisions: specializations.revisions(),
                                isolate,
                                edit: native_root_edit
                                    .as_ref()
                                    .map(|(roots, function, old)| (roots, *function, old.as_ref())),
                                code: edit,
                            }),
                        ),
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
                outgrown = keep_shared && shared_instances::outgrown(&module);
                if keep_shared && options.timings {
                    let count = module.repeated_instances();
                    eprintln!("the kept object lacks {count} shared instances");
                }
                let root_bridge = module.native_edit_bridge();
                let (objects, files, _) =
                    compile_executable_object(&mut module, target, output, options, &mut timings)
                        .ok()?;
                let result = link_executable_with_prepared_native(
                    ExecutableLink {
                        output,
                        target,
                        name: &input.name,
                        options,
                        native: &effective_native,
                        dependencies: &state.objects,
                        objects: &objects,
                        specialization: Some(&specializations),
                        image_revisions: None,
                        native_ahead: native_ahead.as_ref(),
                    },
                    &mut timings,
                    None,
                    false,
                    root_bridge,
                )
                .ok()?;
                library_code = module.take_library_code();
                native_roots = module.take_native_roots();
                kept = (keep_shared && !outgrown).then(|| shared_instances::Kept {
                    objects,
                    files,
                    shared: Some(specializations.revisions().1),
                });
                Some(result)
            })();
            if let Some(result) = result {
                if options.timings && specializations.reused() {
                    eprintln!("reused compiled dependency specializations");
                }
                if outgrown {
                    // Collecting the instances again is cheaper than
                    // compiling them after each edit.
                    specializations.discard(output);
                }
                specializations.publish(output, &mut timings);
                linked = Some(result);
            }
        }
        // An edit can reach code that no object has. Build a new one then.
        if linked.is_none()
            && let Some(dependencies) = &shared_inputs
            && let Some(compilation) = compilation
            && let Some(cache) = shared_cache.or_else(|| {
                specialization_object::Cache::empty(kept_checksums.as_deref()?, options)
            })
        {
            let required =
                executable_roots(compilation.required_functions, hir.items.core.functions);
            let inputs = shared_instances::Inputs {
                cache,
                dependencies,
                graph: shared_graph.unwrap_or(shared_instances::Graph::Waiting(None)),
                dependency_counts,
                live_only: live_instances_only,
                defer_closures: defer_link_closures,
                compilation: flux_codegen::Compilation {
                    required_functions: &required,
                    ..compilation
                },
                codegen: (&hir, &typed, &mir),
            };
            let link = ExecutableLink {
                output,
                target,
                name: &input.name,
                options,
                native: &effective_native,
                dependencies: &state.objects,
                objects: &[] as &[Vec<u8>],
                specialization: None,
                image_revisions: None,
                native_ahead: native_ahead.as_ref(),
            };
            match shared_instances::build(inputs, link, &mut timings) {
                Ok((result, inputs)) => {
                    linked = Some(result);
                    kept = Some(inputs);
                }
                Err(error) if options.timings => {
                    eprintln!("cannot keep shared instances: {error}");
                }
                Err(_) => {}
            }
        }
        if linked.is_none()
            && let Some((cache, dependencies)) = demand_cache.zip(demand_inputs.as_ref())
            && let Some(compilation) = compilation
        {
            let previous = if options.optimized() {
                None
            } else {
                crate::artifact_cache::reusable_demand_objects(
                    output,
                    &configuration,
                    state.dependencies.len(),
                    &executable_dependency_hashes(&state.dependencies),
                    input.environment.as_ref(),
                )
                .map(|candidate| candidate.objects)
            };
            // This executable still has the same source and dependency
            // interfaces. Keep the single body cache for the edited library.
            if previous.is_some()
                && std::env::var_os("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES").is_some()
                && !check_bodies::retains(&input.file)
            {
                body_cache = None;
            }
            let demand = DemandSpecialization {
                cache,
                dependencies,
                changes: libraries.cache.map(|cache| &cache.independent),
                imports: &state.dependencies,
                indices: &own_indices,
                entry_configuration: entry_probe::enabled(options)
                    .then(|| {
                        let leaf = state.dependencies.last()?.hash;
                        let mut names = aliases.clone();
                        for (_, hash) in &mut names {
                            if *hash == leaf {
                                *hash = [0; 32];
                            }
                        }
                        self::configuration(
                            input,
                            options,
                            kind,
                            capability,
                            &names,
                            native,
                            macro_freshness,
                        )
                        .ok()
                    })
                    .flatten(),
                defer_closures: defer_link_closures,
                compilation,
                codegen: (&hir, &typed, &mir),
                previous,
            };
            match specialize_on_demand(
                demand,
                ExecutableLink {
                    output,
                    target,
                    name: &input.name,
                    options,
                    native: &effective_native,
                    dependencies: &state.objects,
                    objects: &[],
                    specialization: None,
                    image_revisions: None,
                    native_ahead: native_ahead.as_ref(),
                },
                &mut timings,
            ) {
                Ok((result, objects)) => {
                    linked = Some(result);
                    demand_objects = objects;
                }
                Err(error) if options.timings => {
                    eprintln!("Selective specialization failed: {error}");
                }
                Err(_) => {}
            }
        }
        if linked.is_some() {
            None
        } else {
            let required_instances;
            let compilation = match (&shared_inputs, compilation) {
                (Some(dependencies), Some(compilation)) => {
                    required_instances =
                        dependencies.required_instances(&hir.items, &state.dependencies)?;
                    Some(flux_codegen::Compilation {
                        required_instances: &required_instances,
                        ..compilation
                    })
                }
                (_, compilation) => compilation,
            };
            // An edit to a dependency changes its hash, but not its identity.
            let named: Vec<_> = (aliases.iter())
                .map(|(name, hash)| {
                    let dependency = state.dependencies.iter().find(|d| d.hash == *hash);
                    let identity = dependency.and_then(|dependency| {
                        (identities.iter()).find(|(krate, _)| *krate == dependency.krate)
                    });
                    (
                        name.clone(),
                        identity.map_or(*hash, |&(_, identity)| identity),
                    )
                })
                .collect();
            let named_configuration = self::configuration(
                input,
                options,
                kind,
                capability,
                &named,
                native,
                macro_freshness,
            )?;
            let context = native::NativeCodegenContext {
                mode: &mode,
                output,
                hir: &hir,
                typed: &typed,
                mir: &mir,
                own,
                own_indices: &own_indices,
                objects: &state.objects,
                dependencies: &state.dependencies,
                configuration: &named_configuration,
                identities: &identities,
                partitioned_program,
                stored_summaries: stored_summaries.as_ref(),
            };
            let publish = pipeline.as_ref().and_then(|stage| stage.publish);
            let pipeline_encoding = publish.is_some()
                && std::env::var_os("FLUX_EXPERIMENT_PIPELINE_ENCODING").is_some();
            // Only an executable reads what lowering adds to the metadata, and
            // it waits for the complete archive. Other dependents start now.
            // A checked archive may still have to be compiled from source.
            if let Some(publish) = publish.filter(|_| !pipeline_encoding && !archive_mir) {
                let metadata = timings.time("pipeline metadata", || {
                    write_checked_with_indices(
                        CheckedCrate {
                            items: &hir.items,
                            sigs: &typed.sigs,
                            mir: &mir,
                            krate: own,
                            hash: published,
                            content: hash,
                            dependencies: &state.dependencies,
                            immutable,
                            object: None,
                            required_instances: &[],
                            freshness: None,
                        },
                        &own_indices,
                        &[],
                        &function_summary,
                        native_namespace,
                    )
                })?;
                publish(PipelineMetadata::Encoded(&metadata))?;
                metadata_published = true;
            }
            // Publishing returned the reserved slots to the graph, which first
            // gives them to the dependents. Lowering can use the others.
            let wait = std::time::Duration::from_millis(u64::from(metadata_published));
            let native::NativeCodegenOutput { lowered, symbols } =
                crate::backend_workers::with_idle_slots(wait, || {
                    native::lower_native(
                        context,
                        compilation,
                        library_reachability.as_ref(),
                        library_edit,
                        &mut timings,
                    )
                })?;
            imported_symbols = symbols;
            let mut lowered = match lowered {
                Ok(lowered) => lowered,
                Err(_) if archive_mir => {
                    // No metadata has been announced in this case. Retry
                    // from source if the backend needs unavailable context.
                    if options.timings {
                        eprintln!("rechecking {} for native lowering", input.name);
                    }
                    drop((
                        mir,
                        typed,
                        hir,
                        loaded,
                        state.objects,
                        state.dependencies,
                        state.db,
                    ));
                    return compile_native_pipelined(
                        input,
                        ArtifactOutput {
                            path: output,
                            pipeline,
                            specializations: None,
                            check,
                            stale_source,
                            unpublished_snapshot,
                            checked_artifact: None,
                        },
                        options,
                        kind,
                        metadata_only,
                        libraries,
                        native,
                    );
                }
                Err(mut errors) => {
                    if !projecting {
                        report_all(&state.db, &mut errors);
                    }
                    return Err("cannot lower crate".into());
                }
            };
            object_requirements = std::mem::take(&mut lowered.required_instances);
            let library_backend =
                kind == CrateType::Lib && !partitioned_program && units.get() == 1;
            let library_split = library_backend
                && crate::backend_units::splits(
                    &lowered,
                    crate::backend_units::Program::Library,
                    library_units(options)?,
                    options.release(),
                )?;
            let workers = crate::backend_workers::limit().get();
            let overlap_metadata = reused_interface
                && library_backend
                && pipeline_encoding
                && workers > 1
                && std::env::var_os("FLUX_EXPERIMENT_OVERLAP_STABLE_METADATA").is_some();
            let checked = || CheckedCrate {
                items: &hir.items,
                sigs: &typed.sigs,
                mir: &mir,
                krate: own,
                hash: published,
                content: hash,
                dependencies: &state.dependencies,
                immutable,
                object: None,
                required_instances: &object_requirements,
                freshness: None,
            };
            let mut encode_sections = |summary: &_, previous| {
                semantic::encode_checked_sections(
                    &checked(),
                    &own_indices,
                    summary,
                    previous,
                    retain_mir_groups,
                    native_namespace,
                    archive_ids.take(),
                )
            };
            let report_mir_groups = |sections: &semantic::CheckedSections| {
                if !options.timings {
                    return;
                }
                if let Some((reused, total)) = sections.mir_group_counts() {
                    eprintln!("MIR groups reused: {reused}/{total}");
                }
                if let Some((reused, total)) = sections.closure_group_counts() {
                    eprintln!("MIR closure groups reused: {reused}/{total}");
                }
            };
            if let Some(publish) = publish.filter(|_| !overlap_metadata && !metadata_published) {
                let metadata = timings.time("pipeline metadata", || {
                    if pipeline_encoding {
                        let mut sections = encode_sections(
                            &function_summary,
                            std::mem::take(&mut previous_sections),
                        )?;
                        report_mir_groups(&sections);
                        let archive = crate::flib::time("pipeline archive encode", || {
                            if stream_archive {
                                sections.encode_pipeline_archive()
                            } else {
                                sections
                                    .archive(None, None, &[])?
                                    .encode()
                                    .map_err(|e| e.to_string())
                            }
                        })?;
                        pipeline_sections = Some(sections);
                        Ok(archive)
                    } else {
                        write_checked_with_indices(
                            checked(),
                            &own_indices,
                            &[],
                            &function_summary,
                            native_namespace,
                        )
                    }
                })?;
                publish(PipelineMetadata::Encoded(&metadata))?;
                metadata_published = true;
            }
            // A program too small to split compiles as any single object does.
            let partitioned_program = partitioned_program
                && (lowered.keeps_summaries()
                    || crate::backend_units::splits(
                        &lowered,
                        crate::backend_units::Program::Whole { lto: options.lto },
                        units,
                        options.release(),
                    )?);
            let object = if partitioned_program {
                // The lowered program owns its IR, and only a retained
                // build reads the imported MIR again. Free it while the
                // units compile: it is several hundred megabytes. A program
                // with summarized definitions lowers some of them first.
                let release_mir = kind == CrateType::Bin && body_cache.is_none();
                let summarized = lowered.summarized() > 0;
                if release_mir && !summarized {
                    dependency_chunks = options.timings.then(|| dependency_reads(&mir));
                    flux_codegen::release(std::mem::take(&mut mir));
                }
                let optimization = options.object_options().optimization;
                let lower_summarized =
                    |lowered: &mut flux_codegen::LoweredCrate,
                     symbols: Option<(&[usize], &[usize])>| {
                        flux_codegen::lower_summarized(
                            &hir,
                            &typed,
                            &mir,
                            &identities,
                            optimization,
                            lowered,
                            symbols,
                        )
                        .map_err(|_| "cannot lower crate".to_owned())
                    };
                let relower = || {
                    flux_codegen::lower_program(
                        &hir,
                        &typed,
                        &mir,
                        &identities,
                        optimization,
                        None,
                        None,
                    )
                    .map_err(|_| "cannot lower crate".to_owned())
                };
                let summaries_file = crate::backend_units::summaries_file(output);
                let keeps_summaries = lowered.keeps_summaries();
                let objects = timings.time("backend units (parallel inclusive)", || {
                    crate::backend_units::compile_program(
                        &mut lowered,
                        units,
                        crate::backend_units::Program::Whole { lto: options.lto },
                        "0",
                        target,
                        output,
                        options.object_options(),
                        options.timings,
                        keeps_summaries.then_some(crate::backend_units::Summarized {
                            lower: &lower_summarized,
                            relower: &relower,
                            store: &summaries_file,
                        }),
                    )
                })?;
                if release_mir && summarized {
                    dependency_chunks = options.timings.then(|| dependency_reads(&mir));
                    flux_codegen::release(std::mem::take(&mut mir));
                }
                // Freeing a whole program's functions takes about 0.2 s; the
                // link does not need to wait for it.
                flux_codegen::release(std::mem::take(&mut lowered.module));
                objects
            } else if units.get() > 1 && (!whole_program || builtin_object) {
                timings.time("backend units (parallel inclusive)", || {
                    crate::backend_units::compile(
                        lowered.module,
                        units,
                        target,
                        output,
                        options.panic_strategy,
                    )
                })?
            } else if kind == CrateType::Bin && link_dependency_objects {
                // The lowered executable owns its IR. Free the imported MIR
                // before the backend allocates its code generation state.
                dependency_chunks = options.timings.then(|| dependency_reads(&mir));
                drop(std::mem::take(&mut mir));
                let (objects, files, _) =
                    compile_executable_object(&mut lowered, target, output, options, &mut timings)?;
                own_files = Some(files);
                objects
            } else {
                let compile = |timings: &mut crate::build::Timings| {
                    if !library_split {
                        if library_reachability.is_some_and(|inputs| inputs.retain_code) {
                            library_code = timings.time("retain single-unit library IR", || {
                                lowered.retain_library_code()
                            });
                        }
                        return compile_object(&mut lowered, target, options, timings)
                            .map(|object| vec![object]);
                    }
                    let object_options = options.object_options();
                    let salt = if crate::backend_units::reuse_library_units(object_options) {
                        native_namespace.as_ref().unwrap_or(&published)
                    } else {
                        &hash
                    };
                    let objects = timings.time("backend units (parallel inclusive)", || {
                        crate::backend_units::compile_program(
                            &mut lowered,
                            library_units(options)?,
                            crate::backend_units::Program::Library,
                            &crate::backend_units::salt(salt),
                            target,
                            output,
                            object_options,
                            options.timings,
                            None,
                        )
                    })?;
                    library_code = lowered.take_library_code();
                    Ok(objects)
                };
                if overlap_metadata {
                    // Publish once after both outputs are ready. The earlier
                    // interface still names this library for its consumers.
                    std::thread::scope(|scope| {
                        let metadata = std::thread::Builder::new()
                            .stack_size(8 * 1024 * 1024)
                            .spawn_scoped(scope, || {
                                let now = std::time::Instant::now();
                                let sections = encode_sections(
                                    &std::sync::OnceLock::new(),
                                    std::mem::take(&mut previous_sections),
                                );
                                (sections, now.elapsed())
                            })
                            .map_err(|error| format!("cannot start metadata encoder: {error}"))?;
                        let objects = crate::backend_workers::with_limit(workers - 1, || {
                            compile(&mut timings)
                        });
                        let (sections, elapsed) =
                            metadata.join().expect("metadata encoder panicked");
                        let sections = sections?;
                        report_mir_groups(&sections);
                        timings.record("overlapped library metadata", elapsed);
                        pipeline_sections = Some(sections);
                        objects
                    })?
                } else {
                    compile(&mut timings)?
                }
            };
            Some(object)
        }
    };
    if promoted_mir {
        if options.timings {
            let artifact = if kind == CrateType::Lib {
                "library"
            } else {
                "executable"
            };
            eprintln!("reused checked {artifact} semantics for {}", input.name);
        }
        if !warnings.is_empty() {
            eprint!("{warnings}");
        }
    }
    let publication = publication::Publication {
        input,
        output,
        hir: &hir,
        own,
        own_indices: &own_indices,
        dependencies: &state.dependencies,
        configuration: &configuration,
        hash,
        macro_freshness,
    };
    if kind == CrateType::Bin && !checked_only {
        publication.finish_executable(
            publication::ExecutableOutput {
                target,
                options,
                effective_native: &effective_native,
                native_ahead: native_ahead.as_ref(),
                dependency_objects: &state.objects,
                object: object.as_deref(),
                linked,
                imported_symbols,
                own_files,
                kept,
                demand_objects,
            },
            &mut timings,
        )?;
    } else if let Some(projection) = pipeline
        .as_mut()
        .and_then(|stage| stage.projected_root.as_mut())
    {
        let dependency_hashes: Vec<_> = state.dependencies.iter().map(|d| d.hash).collect();
        let sources = crate::flib::time("projected library source snapshot", || {
            Snapshot::observe_projection(
                &hir.items,
                own,
                &own_indices,
                &configuration,
                &dependency_hashes,
                projection.physical,
            )
        })?;
        let (Some(sources), Some(namespace), Some(objects)) = (sources, native_namespace, object)
        else {
            return Ok(false);
        };
        *projection.result = Some(ProjectedLibrary {
            sources,
            namespace,
            objects,
        });
    } else {
        let dependency_hashes: Vec<_> = state.dependencies.iter().map(|d| d.hash).collect();
        let freshness = crate::flib::time("library source snapshot", || {
            if input.host_macros.is_some() {
                Snapshot::capture_macro_wrapper(
                    &hir.items,
                    own,
                    &own_indices,
                    &configuration,
                    &dependency_hashes,
                )
            } else {
                Snapshot::capture_with_indices(
                    &hir.items,
                    own,
                    &own_indices,
                    &configuration,
                    &dependency_hashes,
                    macro_freshness,
                )
            }
        })?;
        if let Some(snapshot) = unpublished_snapshot {
            // Native code generation still checked the replacement. No
            // downstream crate needs its interface, objects or archive.
            *snapshot = freshness;
            return Ok(true);
        }
        // Only archives whose source executed macros need an expansion
        // recheck. Ordinary edits go directly to the full loader.
        let checked_dependencies = if !checked_dependencies.is_empty()
            && hir.items.crates[own.0 as usize].expanded_host_macros()
        {
            checked_dependencies.push(u8::from(!body_observed_inputs));
            checked_dependencies.as_slice()
        } else {
            &[]
        };
        let destination = pipeline.as_ref().map_or(output, |stage| stage.output);
        let publish = pipeline
            .as_ref()
            .filter(|_| !metadata_published)
            .and_then(|stage| Some((stage.publish?, stage.sync_cache)));
        retained_sections = publication.finish_library(
            publication::LibraryOutput {
                destination,
                publish,
                object,
                pipeline_sections,
                stream_archive,
                save_build: build_configuration.is_some() && body_cache.is_some(),
                check_cache: check
                    && metadata_only
                    && libraries.cache.is_some()
                    && libraries.dependency_files.is_some(),
                checked_dependencies,
                freshness: freshness.as_ref(),
                typed: &typed,
                mir: &mir,
                published,
                object_requirements,
                function_summary: &function_summary,
                native_namespace,
            },
            &mut timings,
        )?;
        // A host expansion can travel with its checked archive only if
        // collection saw all its inputs and Cargo permits snapshot reuse.
        if reuse_archives
            && !reused_interface
            && freshness.is_some()
            && (!hir.items.crates[own.0 as usize].expanded_host_macros()
                || (!body_observed_inputs
                    && !checked_dependencies.is_empty()
                    && !hir.items.crates[own.0 as usize].macro_inputs_require_expansion()))
            && package_dependencies(&hir.items, &state.dependencies)
            && let Some(interface) = &interface
        {
            unused_exports::archive::Local {
                source: source_hash.local,
                interface: interface.local,
                expansion: (!checked_dependencies.is_empty())
                    .then(|| crate::flib::digest(checked_dependencies)),
            }
            .remember(published, hash);
        }
        if metadata_only
            && warnings.is_empty()
            && input.host_macros.is_none()
            && let Some((checksum, freshness)) = delta_checksum.zip(freshness)
        {
            delta = Some(check_delta::RetainedInputs {
                output: output.to_owned(),
                content: hash,
                checksum,
                freshness,
            });
        }
    }
    if kind == CrateType::Bin
        && !options.optimized()
        && !projecting
        && libraries.cache.is_some()
        && unused_exports::enabled()
    {
        unused_exports::remember(
            output,
            check,
            hash,
            &hir.items,
            &own_indices,
            &state.dependencies,
        );
    }
    if libraries.cache.is_some() && !pipeline.as_ref().is_some_and(|stage| stage.transient) {
        save_warnings(output, &warnings);
    }
    if options.timings {
        let [chunks, values] = dependency_chunks.unwrap_or_else(|| dependency_reads(&mir));
        if chunks.1 != 0 {
            eprintln!("dependency function chunks read {}/{}", chunks.0, chunks.1);
        }
        if values.1 != 0 {
            eprintln!("dependency value groups read {}/{}", values.0, values.1);
        }
    }
    if let Some(cache) = body_cache {
        if let Some(configuration) = build_configuration {
            let retained = check_bodies::CheckedBuild::retain(
                &hir,
                &own_indices.files,
                configuration,
                (output, edited_source),
                typed,
                mir,
                check_bodies::BuildArtifacts {
                    code: library_code,
                    native_roots,
                    imported_roots: (kind == CrateType::Bin
                        && std::env::var_os("FLUX_EXPERIMENT_NATIVE_IMPORTED_ROOTS").is_some()
                        && roots.functions.capacity() <= 65_536)
                        .then_some(roots),
                    requirements: retained_sections.requirements,
                    mir_groups: retained_sections.mir_groups,
                    interface: interface.filter(|_| retain_interface),
                    declarations: retained_sections.declarations,
                },
            );
            crate::flib::time("save checked build", || cache.save(&mut hir, retained));
            return Ok(true);
        }
        cache.save(&mut hir, None);
    }
    if let Some((delta, imported)) = delta.zip(delta_imported) {
        check_delta::save(delta, state.db, hir, typed, mir, imported, own_indices);
        return Ok(true);
    }
    // Large dependency graphs leave independent HIR, MIR and type tables to
    // release. Use a reserved slot once the output no longer borrows them.
    if workers > 1 && (kind == CrateType::Bin || state.dependencies.len() >= 32) {
        let db = state.db;
        if check || kind == CrateType::Bin {
            // Nothing after a check or an executable needs this memory, so
            // the job does not wait for it. A library does, also one that
            // only writes metadata: the next crate would hold its own
            // tables and these at once.
            let inputs = (state.objects, shared_inputs, roots);
            let _ = std::thread::Builder::new().spawn(move || {
                drop((mir, typed, loaded));
                drop((hir, db, inputs));
            });
        } else {
            std::thread::scope(|scope| {
                let _ = std::thread::Builder::new().spawn_scoped(scope, move || {
                    drop((mir, typed, loaded));
                });
                drop((hir, db));
            });
        }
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
        && crate::builtins::has_staged_libraries()
        && (supports_dependency_specializations(options) || debug_specializations(options))
}

/// Whether optimized executables link an object of the instances that their
/// dependencies need. A whole program compiles those itself.
pub fn supports_dependency_specializations(options: BuildOptions) -> bool {
    specialization_target()
        && options.release()
        && !whole_program(&flux_codegen::NativeLink::default(), options)
}

/// Whether an unoptimized executable keeps the instances that its
/// dependencies need in an object of their own, so that an edit of the
/// executable compiles only its own code.
fn debug_specializations(options: BuildOptions) -> bool {
    // The executable already loads the dependency graph. Avoid loading it
    // again to look for a shared library companion on the debug build path.
    specialization_target()
        && !options.optimized()
        && !options.jit
        && std::env::var_os("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS")
            .is_none_or(|value| value != "0")
}

/// Whether the kept object also has the instances that the executable itself
/// reaches. Asking for the experiment by name selects its demand probe.
fn keeps_shared_instances(options: BuildOptions) -> bool {
    debug_specializations(options)
        && std::env::var_os("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS").is_none()
}

/// Whether neither the crate nor anything it depends on is edited in place.
fn is_immutable(input: &SourceInput, dependencies: &[semantic::Dependency]) -> bool {
    input.immutable_source && dependencies.iter().all(|library| library.immutable)
}

/// Whether a library leaves the instances that do not name its crate to the
/// executable, which keeps them in an object of its own. Nobody edits a
/// package from a registry, so it defines them, for all its dependents.
fn defers_shared_instances(
    input: &SourceInput,
    options: BuildOptions,
    kind: CrateType,
    capability: Capability,
) -> bool {
    kind == CrateType::Lib
        && capability == Capability::Object
        && !input.immutable_source
        && crate::builtins::has_staged_libraries()
        // As in `keeps_shared_instances`. How the executable links and runs
        // does not matter: every executable can compile the instances, and
        // its libraries stay fresh when that changes.
        && cfg!(all(target_arch = "aarch64", target_os = "macos"))
        && !options.optimized()
        && std::env::var_os("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS").is_none()
}

fn specialization_target() -> bool {
    cfg!(all(target_arch = "aarch64", target_os = "macos")) && native_cutoff_enabled()
}

fn large_specialization_graph(state: &DependencyState) -> bool {
    // Small graphs are cheaper to complete directly. Larger graphs can
    // provide many requirements from exports the link will discard.
    state.requirement_count >= 4096
}

// The specialization graph can omit libraries that precede other crates
// in link order. Always use the IDs assigned by this exact load.
fn specialization_crates(
    state: &DependencyState,
) -> (Vec<(flux_hir::CrateId, [u8; 32])>, Vec<flux_hir::CrateId>) {
    let hashes = state
        .dependencies
        .iter()
        .map(semantic::Dependency::native_identity)
        .collect();
    let imports = state
        .dependencies
        .iter()
        .filter(|d| state.items.module_of(d.krate).into_raw() >= state.items.core.modules)
        .map(|d| d.krate)
        .collect();
    (hashes, imports)
}

/// Completes the concrete Rust requirements of the checked library graph.
pub fn prepare_library_specializations(
    library: &Path,
    files: &[&Path],
    artifacts: &semantic::FreshArtifacts,
    options: BuildOptions,
    executable: Option<&Path>,
) -> Option<specialization_object::Specializations> {
    crate::builtins::select_for_strategy(options.panic_strategy).ok()?;
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy).ok()?;
    if !crate::builtins::has_staged_libraries() {
        return None;
    }
    crate::builtins::activate_selected().ok()?;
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
        specialization_object::Cache::open(library, &checksums, None, options, false)
    })?;
    let mut object = if cache.needs_build() {
        if let Some(output) = executable
            && specialization_object::Cache::open_demand(output, &checksums, options, false)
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
                    dependencies::defers_dependency_mir(),
                    true,
                    None,
                )
            })
            .ok()?;
        // The executable selects what it needs from a large graph.
        if large_specialization_graph(&state) {
            return None;
        }
        let native = native_function_symbols(&state.objects).ok()?;
        let (loaded, mut imported) = prepare_semantics(&mut state).ok()?;
        let (hashes, crates) = specialization_crates(&state);
        if options.timings {
            eprintln!("Preparing native specializations for {}", library.display());
        }
        cache.prepare(
            Some((state.items, &loaded, &mut imported)),
            &native,
            library,
            flux_codegen::Compilation {
                kind: flux_codegen::OutputKind::DependencySpecializations,
                crate_hashes: &hashes,
                imported: &crates,
                builtin_object: crate::builtins::active()
                    .is_some_and(|suite| suite.use_object(options.optimized())),
                required_functions: &[],
                required_instances: &[],
                defer_shared: false,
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
    let units = crate::backend_units::executable_units(module, options)?;
    if units.get() == 1 {
        return Ok((
            vec![compile_object(module, target, options, timings)?],
            None,
            false,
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
            None,
        )
    })
}

/// What lets a whole program reuse the instances of its last build.
struct ProgramInputs<'a> {
    /// Names the program.
    program: [u8; 32],
    /// The compiler, the configuration, the crates and the items of those
    /// that are not in `rows`.
    environment: [u8; 32],
    /// The items, signatures and constants of each crate after the built-in
    /// ones.
    rows: Vec<flux_hir::flib::CrateRows>,
    bodies: BodyIdentities<'a>,
}

fn program_inputs<'a>(
    checked: &semantic::CheckedCrate<'a>,
    own_indices: &flux_hir::flib::CrateIndices,
    output: &Path,
    configuration: &[u8],
    identities: &[(flux_hir::CrateId, [u8; 32])],
) -> Result<ProgramInputs<'a>, String> {
    let semantic::CheckedCrate {
        items,
        krate: own,
        dependencies,
        ..
    } = *checked;
    let mut e = Encoder::new();
    let encode = |result: Result<(), flux_hir::flib::Error>| result.map_err(|e| e.to_string());
    encode("flux-program-reuse-v3".encode(&mut e))?;
    encode(crate::flib::compiler_identity()?.as_slice().encode(&mut e))?;
    let builtins = crate::builtins::payload_checksum();
    encode(builtins.as_ref().map(|hash| hash.as_slice()).encode(&mut e))?;
    encode(configuration.encode(&mut e))?;
    for (krate, identity) in identities {
        encode(krate.0.encode(&mut e))?;
        encode(identity.as_slice().encode(&mut e))?;
    }
    let ids = semantic::artifact_ids(own_indices, own, dependencies)?;
    let rows = crate::flib::time("program items by name", || {
        crate::crate_rows::of_program(checked, own_indices, ids.clone(), identities)
    });
    let comparable = rows.is_ok();
    encode(comparable.encode(&mut e))?;
    let rows = rows.unwrap_or_default();
    if !comparable {
        for dependency in dependencies {
            encode(dependency.hash.as_slice().encode(&mut e))?;
        }
        let interface = semantic::interface_hash(
            checked,
            (own_indices, ids),
            configuration,
            &std::sync::OnceLock::new(),
            |_| false,
            semantic::Dependents::Check,
            false,
        )?;
        encode(interface.hash.as_slice().encode(&mut e))?;
    }
    let mut contents: Vec<_> = (items.crates.iter())
        // The compiler and the built-in suite cover the built-in crates.
        .map(|data| (data.root.into_raw() < items.core.modules).then_some(flux_codegen::COVERED))
        .collect();
    for dependency in dependencies {
        // An edit to a library changes the content of its dependents, even if
        // they compile to the same code.
        let code = (dependency.rows.as_ref()).filter(|_| comparable);
        contents[dependency.krate.0 as usize] =
            Some(code.map_or(dependency.content, |rows| rows.code()));
    }
    contents[own.0 as usize] = Some(match rows.last() {
        Some(rows) => rows.code(),
        None => crate_hash_with_indices(items, own, own_indices, dependencies, configuration)?,
    });
    Ok(ProgramInputs {
        program: crate::flib::digest(output.as_os_str().as_encoded_bytes()),
        environment: crate::flib::digest(&e.into_bytes()),
        rows,
        bodies: BodyIdentities {
            items,
            contents,
            closures: std::sync::RwLock::default(),
        },
    })
}

/// Identifies the bodies that instances are made from by the content of their
/// crates: an instance's own function's, and those of the closures that its
/// generic arguments name, because a call of a closure is an instance of a
/// trait's method.
struct BodyIdentities<'a> {
    items: &'a flux_hir::ItemTree,
    /// The content of each crate, if it is known.
    contents: Vec<Option<[u8; 32]>>,
    /// The crates of the closures in each type that has some, ascending.
    closures: std::sync::RwLock<HashMap<flux_ty::Ty, std::sync::Arc<[u32]>>>,
}

impl BodyIdentities<'_> {
    fn of(&self, instance: flux_mir::mono::Instance) -> Option<[u8; 32]> {
        let function = self.function_crate(instance.function);
        let mut identity = self.contents[function as usize]?;
        if !instance.args.iter().any(|ty| ty.has_closures()) {
            return Some(identity);
        }
        let mut crates = vec![function];
        for &ty in instance.args.iter().filter(|ty| ty.has_closures()) {
            for &krate in &*self.closure_crates(ty) {
                if !crates.contains(&krate) {
                    crates.push(krate);
                }
            }
        }
        for &krate in &crates[1..] {
            // The contents are independent digests, so their sum changes
            // when any of them does.
            let content = self.contents[krate as usize]?;
            identity.iter_mut().zip(content).for_each(|(a, b)| *a ^= b);
        }
        Some(identity)
    }

    fn function_crate(&self, function: flux_hir::FunctionId) -> u32 {
        self.items.modules[self.items.functions[function].loc.module]
            .krate
            .0
    }

    fn closure_crates(&self, ty: flux_ty::Ty) -> std::sync::Arc<[u32]> {
        let known = self.closures.read().unwrap_or_else(|e| e.into_inner());
        if let Some(crates) = known.get(&ty) {
            return std::sync::Arc::clone(crates);
        }
        drop(known);
        let mut crates = std::collections::BTreeSet::new();
        ty.closure_owners(&mut |owner| {
            crates.insert(match owner {
                flux_ty::ClosureOwner::Function(function) => self.function_crate(function),
                flux_ty::ClosureOwner::Const(konst) => {
                    self.items.modules[self.items.consts[konst].loc.module]
                        .krate
                        .0
                }
            });
        });
        let crates: std::sync::Arc<[u32]> = crates.into_iter().collect();
        let mut known = self.closures.write().unwrap_or_else(|e| e.into_inner());
        known.insert(ty, std::sync::Arc::clone(&crates));
        crates
    }
}

/// Whether other crates can compile their own copy of `function`'s body: a
/// generic, `#[inline]` or `const` function's.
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
    crate::backend_units::Program::Library.units(options.codegen_units, options.release())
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

struct ExecutableLink<'a, Bytes> {
    output: &'a Path,
    target: flux_codegen::Target,
    name: &'a str,
    options: BuildOptions,
    native: &'a flux_codegen::NativeLink,
    dependencies: &'a [(std::path::PathBuf, Bytes)],
    objects: &'a [Vec<u8>],
    specialization: Option<&'a specialization_object::Specializations>,
    /// Objects and dependencies in link order, excluding the selected builtins.
    image_revisions: Option<&'a [Option<crate::artifact_cache::ImageObjectRevision>]>,
    /// Native inputs that a helper thread started loading before codegen.
    native_ahead: Option<&'a crate::native_link::Ahead>,
}

struct LinkedExecutable {
    warnings: Vec<String>,
    native: Option<crate::artifact_cache::NativeInputs>,
    output_digest: Option<[u8; 32]>,
}

fn matching_native(
    native: &flux_codegen::NativeLink,
    prior: &crate::native_link::Snapshot,
) -> Option<crate::native_link::Prepared> {
    crate::native_link::load(native).filter(|prepared| *prior == prepared.snapshot)
}

struct DemandSpecialization<'a> {
    cache: specialization_object::Cache,
    dependencies: &'a semantic::DependencyInputs,
    changes: Option<&'a unused_exports::Changes>,
    imports: &'a [semantic::Dependency],
    indices: &'a flux_hir::flib::CrateIndices,
    entry_configuration: Option<Vec<u8>>,
    defer_closures: bool,
    compilation: flux_codegen::Compilation<'a>,
    codegen: (
        &'a flux_hir::Hir,
        &'a flux_ty::TypedFile,
        &'a flux_mir::FileMir,
    ),
    previous: Option<crate::artifact_cache::DemandObjects>,
}

// References from dead dependency bodies do not make embedded functions
// executable roots. The native link checks coverage, including on cache hits.
fn executable_roots(required: &[flux_hir::FunctionId], builtins: u32) -> Vec<flux_hir::FunctionId> {
    required
        .iter()
        .copied()
        .filter(|id| id.into_raw() >= builtins)
        .collect()
}

fn specialize_on_demand(
    mut demand: DemandSpecialization<'_>,
    link: ExecutableLink<'_, impl AsRef<[u8]>>,
    timings: &mut crate::build::Timings,
) -> Result<
    (
        LinkedExecutable,
        Option<crate::artifact_cache::DemandObjects>,
    ),
    String,
> {
    let (native, calls) = specialization_symbols(link.dependencies)?;
    let symbols = if link.options.optimized() {
        None
    } else {
        Some(specialization_symbol_digest(link.options, &native, &calls)?)
    };
    let inputs =
        symbols.map(|symbols| specialization_executable_inputs(demand.compilation, symbols));
    let previous = demand
        .previous
        .take()
        .filter(|objects| Some(objects.inputs) == inputs);
    let (hir, typed, mir) = demand.codegen;
    let lower = |symbols: &HashSet<String>,
                 required_functions: &[flux_hir::FunctionId],
                 parts: Option<&mut flux_codegen::LoweringTimings>| {
        flux_codegen::lower_native_object(
            hir,
            typed,
            mir,
            flux_codegen::Compilation {
                required_functions,
                required_instances: &[],
                ..demand.compilation
            },
            flux_codegen::NativeDefinitions {
                dependencies: &native,
                specializations: Some(symbols),
                specialization_roots: None,
                shared: flux_codegen::SharedDefinitions::Compile,
                edited: None,
                visit_native: false,
            },
            link.options.object_options().optimization,
            parts,
        )
        .map_err(|_| String::from("cannot lower executable"))
    };
    let entry = if previous.is_none() && demand.entry_configuration.is_some() {
        timings.time("entry reuse validation", || {
            entry_probe::candidate(&demand, link.output, &calls)
        })
    } else {
        None
    };
    let mut rebuilt_entry = false;
    // The first executable object exposes dependency calls and their native
    // reachability. Never publish or execute a probe image.
    let (scout, probe_files) = if let Some(files) = previous.as_ref().map(|old| &old.probe)
        && let Some(objects) = timings.time("read specialization probe objects", || {
            crate::artifact_cache::read_relink_objects(files)
        }) {
        if link.options.timings {
            eprintln!("reused specialization probe objects");
        }
        (objects, Some(files.clone()))
    } else if let Some((objects, files)) = entry.as_ref().and_then(|entry| {
        timings.time("rebuild entry unit", || {
            entry.rebuild(&demand, link.target, link.options)
        })
    }) {
        rebuilt_entry = true;
        (objects, Some(files))
    } else {
        let mut required = demand.compilation.required_functions;
        let source_roots;
        if !link.options.optimized() {
            source_roots = executable_roots(required, hir.items.core.functions);
            required = &source_roots;
        }
        let mut module = if link.options.timings {
            timings.time_lowering_phase("specialization probe lowering", |parts| {
                lower(&calls, required, Some(parts))
            })
        } else {
            lower(&calls, required, None)
        }?;
        // The probe resolves calls differently from the linked executable.
        // Keep its backend units in their own cache.
        let probe = link.output.with_extension("specialization-probe.o");
        let (objects, mut files, isolated) =
            compile_executable_object(&mut module, link.target, &probe, link.options, timings)?;
        // An unsplit executable has no backend unit files. Give it the
        // same verified probe record as a partitioned executable.
        if files.is_none()
            && inputs.is_some()
            && let [object] = objects.as_slice()
            && crate::session::daemon_serving()
            && std::env::var_os("FLUX_EXPERIMENT_SINGLE_PROBE").is_some()
        {
            let directory = probe.with_extension("backend-units");
            let path = directory.join("probe.o");
            if std::fs::create_dir_all(&directory).is_ok()
                && crate::flib::write_cache(&path, object).is_ok()
            {
                files = Some(vec![(path, *blake3::hash(object).as_bytes())]);
            }
        }
        if isolated && let (Some(entry), Some(files)) = (&entry, &files) {
            entry.remember(files, typed);
        }
        (objects, files)
    };
    let probe_link = ExecutableLink {
        objects: &scout,
        ..link
    };
    let dependencies = inputs.and_then(|_| demand.dependencies.specialization_inputs());
    let code = dependencies
        .as_ref()
        .and_then(|deps| specialization_object::Cache::key(&deps.code, link.options));
    // A changed caller needs fresh objects. The dependency code, however,
    // was compiled from just the reduced graph. Try the real link first:
    // if the caller needs more instances it will fail, and the probe below
    // will discover them. Never take executable objects from this record.
    if previous.is_none()
        && let (Some(code), Some(deps), Some(inputs), Some(symbols), Some(files)) =
            (code, &dependencies, inputs, symbols, &probe_files)
        && let Some(mut proof) = crate::artifact_cache::recorded_specializations(link.output)
        && proof.dependencies == code
        && let Some(probe) = specialization_probe_key(deps.link, link.options)
        && let Some(mut specialized) = timings
            .time("read compatible dependency specializations", || {
                demand.cache.reuse_demand(link.output, &proof)
            })
        && let Ok(result) = link_executable_with_prepared_native(
            ExecutableLink {
                specialization: Some(&specialized),
                ..probe_link
            },
            timings,
            None,
            rebuilt_entry,
            None,
        )
    {
        if link.options.timings {
            if rebuilt_entry {
                eprintln!("reused {} non-entry probe units", files.len() - 1);
            }
            eprintln!("linked updated executable with cached dependency specializations");
        }
        // Keep the original request digest for the payload. Only the
        // successful native link attests coverage of the new caller.
        proof.graph = specialized.revisions().0;
        proof.probe = probe;
        proof.symbols = symbols;
        proof.native = link.native.into();
        specialized.publish_demand(link.output, timings);
        return Ok((
            result,
            Some(crate::artifact_cache::DemandObjects {
                inputs,
                probe: files.clone(),
                linked: Some((proof.payload, files.clone())),
                specialization: Some(proof),
            }),
        ));
    }
    if rebuilt_entry {
        // Only an existing specialization payload and a successful real
        // link can validate this probe. Discover new imports from scratch.
        demand.entry_configuration = None;
        return specialize_on_demand(demand, link, timings);
    }
    let graph = dependencies
        .as_ref()
        .map_or(demand.dependencies, |inputs| &inputs.graph);
    // The exact cache key covers the full ordered graph and codegen options.
    // Also bind the actual lowering graph (which may omit leaves), the native
    // definitions and the original probe selection separately. A matching
    // linker symbol alone does not imply a matching function signature.
    // An omitted leaf must not affect which templates we emit.
    // An exact cache hit or an empty probe needs no second symbol scan.
    let graph_symbols = std::cell::LazyCell::new(|| {
        if dependencies.is_some() && graph.checksums() != demand.dependencies.checksums() {
            native_function_symbols(&graph.native_objects()?).map(Some)
        } else {
            Ok(None)
        }
    });
    let graph_native = || match &*graph_symbols {
        Ok(symbols) => Ok(symbols.as_ref().unwrap_or(&native)),
        Err(error) => Err(error.clone()),
    };
    let guard = symbols.is_some() && unused_exports::specialization_guard();
    let lowering_key = |checksums: &[u8]| -> Result<[u8; 32], String> {
        let mut digest = blake3::Hasher::new();
        hash_symbols(&mut digest, graph_native()?);
        digest.update(checksums);
        Ok(digest.finalize().into())
    };
    let mut independent = demand.changes.filter(|_| guard).and_then(|changes| {
        timings.time("verify independent specializations", || {
            let (full, name) = changes.previous_graph(demand.dependencies)?;
            let previous = specialization_object::Cache::for_demand(&full, link.options)?;
            let reduced = match &dependencies {
                Some(_) => changes.previous_graph(graph)?.0,
                None => full,
            };
            let (reused, selection) =
                demand
                    .cache
                    .reuse_lowering(link.output, previous, lowering_key(&reduced).ok()?)?;
            // A plain ASCII function name is a literal mangled segment.
            // Exclude by-name references, including native aliases and
            // reification wrappers, anywhere in the verified old objects.
            if memchr::memmem::find(reused.bytes(), name.as_bytes()).is_some() {
                return None;
            }
            Some((reused, selection))
        })
    });
    // Only try the old selection with a freshly compiled caller. The real
    // link checks coverage, including any change to live references within
    // the same set of imports. A miss still runs the discovery probe.
    if previous.is_none()
        && !link.options.jit
        && link.target == flux_codegen::Target::Aarch64AppleDarwin
        && let (Some(inputs), Some(files)) = (inputs, &probe_files)
        && let Some((specialized, selection)) = &mut independent
        && let Some((caller, prior)) = &selection.direct
        && specialization_object::caller_link_graph(&scout).as_ref() == Some(caller)
        && let Some(prepared) = timings.time("specialization probe native inputs", || {
            matching_native(link.native, prior)
        })
        && let Ok(result) = link_native_executable(
            ExecutableLink {
                specialization: Some(specialized),
                ..probe_link
            },
            timings,
            Some(prepared),
        )
    {
        // The writer already installed the executable. As on a regular
        // link, a native input that changed during the write prevents
        // recording the result. Never retry discovery after publication.
        if result.native.is_none() {
            return Ok((result, None));
        }
        if link.options.timings {
            eprintln!("reused dependency specializations after a library edit");
            eprintln!("linked independent specializations without a probe");
        }
        specialized.publish_demand(link.output, timings);
        specialized.remember_lowering(lowering_key(&graph.checksums())?, selection.clone());
        // Coverage of this caller says nothing about which leaves were read
        // during lowering. Do not create a reduced-graph proof.
        return Ok((
            result,
            Some(crate::artifact_cache::DemandObjects {
                inputs,
                probe: files.clone(),
                linked: Some((specialized.revisions().1, files.clone())),
                specialization: None,
            }),
        ));
    }
    let names = timings.time("specialization probe link", || {
        with_executable_inputs(&probe_link, |inputs| {
            probe_specialization_imports(inputs, probe_link.native)
        })
    })?;
    if names.is_empty() {
        let result = link_executable(probe_link, timings)?;
        let objects =
            probe_files
                .zip(inputs)
                .map(|(probe, inputs)| crate::artifact_cache::DemandObjects {
                    inputs,
                    probe,
                    linked: None,
                    specialization: None,
                });
        return Ok((result, objects));
    }
    let mut reuse_inputs = code.map(|key| specialization_reuse_key(key, &names));
    let reused = previous
        .as_ref()
        .and_then(|old| old.specialization.as_ref())
        .filter(|proof| Some(proof.inputs) == reuse_inputs)
        .and_then(|proof| {
            timings.time("read compatible dependency specializations", || {
                demand.cache.reuse_demand(link.output, proof)
            })
        });
    let guard = guard && reused.is_none();
    let roots = guard.then(|| {
        let mut digest = blake3::Hasher::new();
        hash_symbols(&mut digest, &names);
        digest.finalize().into()
    });
    let reused = reused.or_else(|| {
        let (reused, selection) = independent?;
        if Some(selection.roots) != roots {
            return None;
        }
        // This proves equality to an exact lowering. It does not prove
        // that lowering never read the last library's function table.
        if dependencies
            .as_ref()
            .is_some_and(|inputs| inputs.requires_unread_leaf)
        {
            reuse_inputs = None;
        }
        Some(reused)
    });
    let mut specialized = if let Some(reused) = reused {
        if link.options.timings {
            eprintln!("reused dependency specializations after a library edit");
        }
        reused
    } else {
        let options = link.options.object_options();
        // Release the checked dependency graph before the backend starts
        // preparing units from the lowered module.
        let specialized_ir = {
            let (state, loaded, mut imported) =
                timings.time("demand specialization dependency IR", || {
                    // Use the actual lowering graph, which may omit unrelated
                    // leaves. The probe's weaker reuse key is insufficient here.
                    if demand.defer_closures
                        && std::env::var_os("FLUX_EXPERIMENT_REUSE_SPECIALIZATION_GRAPH").is_some()
                        && let Some(key) = check_dependencies::Key::for_native_daemon(
                            graph,
                            &graph.checksums(),
                            true,
                        )
                        && let Some((mut state, types, imports)) = key.reuse(&graph.roots)
                    {
                        // A source fork normally rebuilds the impl and trait
                        // indexes while checking the consumer. There is no
                        // source crate in a specialization pass.
                        state.sigs = types.signatures().fork_for_extension();
                        state.sigs.rebuild_flib_indexes(&state.items);
                        let types = prepare_types(&mut state)?;
                        let imported = imports.mir.fork_for_specialization(
                            Arc::new(state.items.clone()),
                            Arc::new(types.signatures().clone()),
                        );
                        if link.options.timings {
                            eprintln!("reused native dependency graph for specialization");
                        }
                        return Ok::<_, String>((state, types, imported));
                    }
                    let state = DependencyState::new()?;
                    let mut state = if demand.defer_closures {
                        state.load_deferred_inputs(graph, false, true, None)?
                    } else {
                        state.load_inputs(
                            graph,
                            false,
                            dependencies::defers_dependency_mir(),
                            false,
                            None,
                        )?
                    };
                    let (types, imports) = prepare_semantics(&mut state)?;
                    Ok((state, types, imports))
                })?;
            let (hashes, imported_crates) = specialization_crates(&state);
            let lowered = specialization_object::lower_dependencies(
                (state.items, &loaded, &mut imported),
                graph_native()?,
                Some(&names),
                flux_codegen::Compilation {
                    kind: flux_codegen::OutputKind::DependencySpecializations,
                    crate_hashes: &hashes,
                    imported: &imported_crates,
                    required_functions: &[],
                    ..demand.compilation
                },
                options.optimization,
                timings,
            )
            .ok_or("cannot lower required dependency specializations")?;
            if let Some(inputs) = &dependencies
                && inputs.requires_unread_leaf
            {
                // Even a native definition can lead the collector to more
                // generic calls through its MIR. Only an untouched lazy
                // function table proves those bodies did not contribute.
                if !state.dependencies.last().is_some_and(|leaf| {
                    imported
                        .mir()
                        .deferred_functions
                        .archive_unread(&leaf.indices.functions)
                }) {
                    reuse_inputs = None;
                } else if link.options.timings {
                    eprintln!("specialization skipped the last library's function bodies");
                }
            }
            lowered
        };
        demand
            .cache
            .compile_lowered(
                specialized_ir,
                None,
                &specialization_object::demand_path(link.output),
                (link.target, options, library_units(link.options)?),
                timings,
            )
            .ok_or("cannot compile required dependency specializations")?
    };
    let (graph_key, payload) = specialized.revisions();
    // The probe's object files contain ordinary executable code. Only the
    // in-memory probe *image* used a synthetic dylib. When the actual objects
    // supply every live import, try a regular debug link with those files.
    // Overlapping generic instances have weak ODR linkage.
    let direct = if !link.options.optimized() && names.is_subset(specialized.symbols()) {
        link_executable(
            ExecutableLink {
                specialization: Some(&specialized),
                ..probe_link
            },
            timings,
        )
        .ok()
    } else {
        None
    };
    let selection = roots.map(|roots| specialization_object::Selection {
        roots,
        direct: direct.as_ref().and_then(|result| {
            let crate::artifact_cache::NativeInputs::Linked(snapshot) = result.native.as_ref()?
            else {
                return None;
            };
            Some((
                specialization_object::caller_link_graph(&scout)?,
                snapshot.clone(),
            ))
        }),
    });
    drop(scout);
    let (result, final_files) = if let Some(result) = direct {
        if link.options.timings {
            eprintln!("linked specialization probe objects with native definitions");
        }
        (result, probe_files.clone())
    } else {
        let (objects, final_files) = if let Some((before, files)) =
            previous.and_then(|old| old.linked)
            && before == payload
            && let Some(objects) = timings.time("read specialized executable objects", || {
                crate::artifact_cache::read_relink_objects(&files)
            }) {
            if link.options.timings {
                eprintln!("reused specialized executable objects");
            }
            (objects, Some(files))
        } else {
            let mut module = timings.time("mono + keel lowering", || {
                lower(
                    specialized.symbols(),
                    demand.compilation.required_functions,
                    None,
                )
            })?;
            let (objects, files, _) = compile_executable_object(
                &mut module,
                link.target,
                link.output,
                link.options,
                timings,
            )?;
            (objects, files)
        };
        let result = link_executable(
            ExecutableLink {
                objects: &objects,
                specialization: Some(&specialized),
                ..link
            },
            timings,
        )?;
        (result, final_files)
    };
    specialized.publish_demand(link.output, timings);
    if let Some(selection) = selection {
        specialized.remember_lowering(lowering_key(&graph.checksums())?, selection);
    }
    let objects =
        probe_files
            .zip(inputs)
            .map(|(probe, inputs)| crate::artifact_cache::DemandObjects {
                inputs,
                probe,
                linked: final_files.map(|files| (payload, files)),
                specialization: reuse_inputs.zip(dependencies).zip(symbols).and_then(
                    |((inputs, dependencies), symbols)| {
                        Some(crate::artifact_cache::DemandSpecializationProof {
                            inputs,
                            dependencies: code?,
                            probe: specialization_probe_key(dependencies.link, link.options)?,
                            symbols,
                            native: link.native.into(),
                            graph: graph_key,
                            payload,
                        })
                    },
                ),
            });
    Ok((result, objects))
}

/// The native cutoffs and explicit roots used when lowering the executable.
fn specialization_executable_inputs(
    compilation: flux_codegen::Compilation<'_>,
    symbols: [u8; 32],
) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(b"flux-specialization-executable-objects-v1");
    digest.update(&[u8::from(compilation.builtin_object)]);
    digest.update(&symbols);
    digest.update(&(compilation.crate_hashes.len() as u64).to_le_bytes());
    for (id, namespace) in compilation.crate_hashes {
        digest.update(&id.0.to_le_bytes());
        digest.update(namespace);
    }
    digest.update(&(compilation.imported.len() as u64).to_le_bytes());
    for id in compilation.imported {
        digest.update(&id.0.to_le_bytes());
    }
    digest.update(&(compilation.required_functions.len() as u64).to_le_bytes());
    for function in compilation.required_functions {
        digest.update(&function.into_raw().to_le_bytes());
    }
    digest.finalize().into()
}

fn specialization_symbols(
    dependencies: &[(PathBuf, impl AsRef<[u8]>)],
) -> Result<(HashSet<String>, HashSet<String>), String> {
    let native = native_function_symbols(dependencies)?;
    let calls = undefined_symbols(dependencies.iter().map(|(_, bytes)| bytes.as_ref()))?
        .into_iter()
        .filter_map(|name| name.strip_prefix('_').map(str::to_owned))
        .collect();
    Ok((native, calls))
}

fn specialization_symbol_digest(
    options: BuildOptions,
    native: &HashSet<String>,
    calls: &HashSet<String>,
) -> Result<[u8; 32], String> {
    let units = crate::backend_units::Program::Executable
        .units(options.codegen_units, options.release())?;
    let mut digest = blake3::Hasher::new();
    digest.update(&(units.get() as u64).to_le_bytes());
    hash_symbols(&mut digest, native);
    hash_symbols(&mut digest, calls);
    Ok(digest.finalize().into())
}

fn specialization_reuse_key(dependencies: [u8; 32], names: &HashSet<String>) -> [u8; 32] {
    let mut digest = blake3::Hasher::new();
    digest.update(&dependencies);
    hash_symbols(&mut digest, names);
    digest.finalize().into()
}

fn specialization_probe_key(link: [u8; 32], options: BuildOptions) -> Option<[u8; 32]> {
    let units = crate::backend_units::Program::Executable
        .units(options.codegen_units, options.release())
        .ok()?;
    let mut digest = blake3::Hasher::new();
    digest.update(&link);
    digest.update(&(units.get() as u64).to_le_bytes());
    specialization_object::Cache::key(digest.finalize().as_bytes(), options)
}

fn hash_symbols(digest: &mut blake3::Hasher, names: &HashSet<String>) {
    let mut names: Vec<_> = names.iter().collect();
    names.sort_unstable();
    digest.update(&(names.len() as u64).to_le_bytes());
    for name in names {
        digest.update(&(name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
    }
}

fn executable_dependency_hashes(dependencies: &[semantic::Dependency]) -> Vec<[u8; 32]> {
    dependencies
        .iter()
        .map(|dependency| dependency.hash)
        .chain(dependencies.iter().map(|dependency| dependency.content))
        .collect()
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
    link: &ExecutableLink<'_, impl AsRef<[u8]>>,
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
    let builtins = crate::builtins::link_object(link.options.optimized());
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
            .map(|((_, bytes), name)| flux_codegen::ObjectInput {
                name,
                bytes: bytes.as_ref(),
            }),
    );
    if let Some(specializations) = link.specialization {
        inputs.extend(specializations.objects().into_iter().map(|bytes| {
            flux_codegen::ObjectInput {
                name: "flux-dependency-specializations",
                bytes,
            }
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
fn relink_inputs<Bytes>(
    output: &Path,
    files: Option<Vec<crate::backend_units::ObjectFile>>,
    objects: Option<&[Vec<u8>]>,
    dependencies: &[(std::path::PathBuf, Bytes)],
    libraries: &[flux_hir::NativeLibrary],
    symbols: [u8; 32],
    shared: Option<[u8; 32]>,
) -> Option<crate::artifact_cache::Relink> {
    let objects = match files {
        Some(files) => files,
        None => {
            // A single object has no unit cache, so keep a copy.
            let [object] = objects? else { return None };
            let mut path = output.as_os_str().to_owned();
            path.push(".relink.o");
            let path = std::path::PathBuf::from(path);
            // The record has the digest, so a lost write is a missing copy.
            crate::flib::write_cache(&path, object).ok()?;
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
        shared,
    })
}

/// Hashes every global symbol the objects define or need. Code generation can
/// also collect defined functions to decide which instances to import.
fn dependency_symbols(
    objects: &[(std::path::PathBuf, impl AsRef<[u8]>)],
    mut functions: Option<&mut std::collections::HashSet<String>>,
) -> Result<[u8; 32], String> {
    use object::{Object, ObjectSymbol};

    let mut defined = Vec::new();
    let mut needed = Vec::new();
    for (path, bytes) in objects {
        let object = object::File::parse(bytes.as_ref()).map_err(|error| {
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
                if let Some(functions) = functions.as_deref_mut()
                    && symbol.is_definition()
                    && symbol.kind() == object::SymbolKind::Text
                {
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
    Ok(hash.finalize().into())
}

pub enum ExecutableReuse {
    Fresh,
    Relinked,
}

pub fn has_sparse_relink(_output: &Path) -> bool {
    #[cfg(target_os = "macos")]
    if crate::artifact_cache::reuse_unchanged_image_objects() {
        return relink_symbols::has_image_proof(_output);
    }
    false
}

/// Relinks a demand build without reading its MIR. The source snapshot and
/// published interfaces have already matched. Read the current archives and
/// check the native cutoffs, the specialization inputs and the probe's roots.
fn relink_demand(
    output: &Path,
    input: &SourceInput,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
    (configuration, hashes): (&[u8], &[[u8; 32]]),
    previous: &mut crate::artifact_cache::DemandCandidate,
) -> Option<LinkedExecutable> {
    let proof = previous.objects.specialization.as_ref()?;
    let (payload, files) = previous.objects.linked.as_ref()?;
    let effective_native = options.native_link(native);
    if *payload != proof.payload || proof.native != (&effective_native).into() {
        return None;
    }
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy).ok()?;
    let builtins = semantic::embedded_hashes().ok()?;
    let paths: Vec<_> = libraries
        .externs
        .iter()
        .map(|(_, path)| path.clone())
        .collect();
    let mut timings = crate::build::Timings::new(options.timings, "specialization relink elapsed");
    let resolved = timings.time("specialization relink dependencies", || {
        semantic::DependencyInputs::resolve(
            &paths,
            &builtins,
            Some(libraries.dependency_files?),
            Some(libraries.cache?),
            semantic::ArchiveRead::SplitObjects,
        )
        .ok()
    })?;
    let (current_configuration, current_hashes, _) = freshness_inputs(
        input,
        options,
        libraries,
        CrateType::Bin,
        native,
        false,
        (builtins, &resolved.freshness_identities()),
    )
    .ok()?;
    if current_configuration != configuration || current_hashes != hashes {
        return None;
    }
    let inputs = timings.time("specialization relink inputs", || {
        resolved.specialization_inputs()
    })?;
    if specialization_object::Cache::key(&inputs.code, options)? != proof.dependencies {
        return None;
    }
    let dependencies = timings
        .time("specialization relink objects", || {
            resolved.native_objects()
        })
        .ok()?;
    let link = ExecutableLink {
        output,
        target: flux_codegen::Target::host()?,
        name: &input.name,
        options,
        native: &effective_native,
        dependencies: &dependencies,
        objects: &[],
        specialization: None,
        image_revisions: None,
        native_ahead: None,
    };
    let probe_key = specialization_probe_key(inputs.link, options)?;
    // The previous link resolved every live reference with this payload.
    // With the same external inputs and relocation graph it still suffices.
    let prepared =
        if proof.probe == probe_key && link.target == flux_codegen::Target::Aarch64AppleDarwin {
            timings.time("specialization probe native inputs", || {
                matching_native(link.native, previous.linked_inputs()?)
            })
        } else {
            None
        };
    if prepared.is_some() {
        if options.timings {
            eprintln!("reused the specialization probe's link inputs");
        }
    } else {
        let (defined, calls) = specialization_symbols(&dependencies).ok()?;
        if specialization_symbol_digest(options, &defined, &calls).ok()? != proof.symbols {
            return None;
        }
        let probe = crate::artifact_cache::read_relink_objects(&previous.objects.probe)?;
        let names = timings.time("specialization probe link", || {
            with_executable_inputs(
                &ExecutableLink {
                    objects: &probe,
                    ..link
                },
                |inputs| probe_specialization_imports(inputs, link.native),
            )
            .ok()
        })?;
        if specialization_reuse_key(proof.dependencies, &names) != proof.inputs {
            return None;
        }
    }
    let cache = specialization_object::Cache::for_demand(&resolved.checksums(), options)?;
    let mut specialized = timings.time("read compatible dependency specializations", || {
        cache.reuse_demand(output, proof)
    })?;
    let executable = timings.time("read specialized executable objects", || {
        crate::artifact_cache::read_relink_objects(files)
    })?;
    let result = link_executable_with_prepared_native(
        ExecutableLink {
            objects: &executable,
            specialization: Some(&specialized),
            ..link
        },
        &mut timings,
        prepared,
        false,
        None,
    )
    .ok()?;
    specialized.publish_demand(output, &mut timings);
    let proof = previous.objects.specialization.as_mut()?;
    proof.graph = specialized.revisions().0;
    proof.probe = probe_key;
    if options.timings {
        eprintln!("relinked with cached dependency specializations");
    }
    Some(result)
}

/// Reuses a verified executable, or links its existing objects when only
/// dependency code changed. Both paths use the same current dependency graph.
pub fn reuse_executable(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
    artifacts: &crate::flib::semantic::FreshArtifacts,
    mut prefetched: Option<PrefetchedRelink>,
) -> Result<Option<ExecutableReuse>, String> {
    let (config, dependencies, published) =
        crate::flib::time("executable dependency identities", || {
            freshness_configuration(
                input,
                options,
                libraries,
                CrateType::Bin,
                native,
                false,
                artifacts,
            )
        })?;
    if crate::artifact_cache::ensure_fresh(
        output,
        &config,
        &dependencies,
        input.environment.as_ref(),
    )? {
        return Ok(Some(ExecutableReuse::Fresh));
    }
    if options.optimized() || whole_program(native, options) {
        return Ok(None);
    }
    if debug_specializations(options)
        && let Some(mut previous) = crate::artifact_cache::reusable_demand_objects(
            output,
            &config,
            published,
            &dependencies,
            input.environment.as_ref(),
        )
        && let Some(linked) = relink_demand(
            output,
            input,
            options,
            libraries,
            native,
            (&config, &dependencies),
            &mut previous,
        )
    {
        for warning in linked.warnings {
            eprintln!("warning: {warning}");
        }
        crate::artifact_cache::record(
            output,
            linked.output_digest,
            Some(&previous.snapshot),
            [0; 32],
            linked.native,
            None,
            Some(previous.objects),
        )?;
        return Ok(Some(ExecutableReuse::Relinked));
    }
    let Some(crate::artifact_cache::RelinkCandidate {
        snapshot,
        relink,
        native: _previous_native,
        digest: _previous_digest,
    }) = crate::artifact_cache::relinkable(
        output,
        &config,
        &dependencies,
        published,
        input.environment.as_ref(),
    )?
    else {
        return Ok(None);
    };
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy)?;
    let mut timings = crate::build::Timings::new(options.timings, "relink scoped elapsed");
    // Only artifacts of the current dependency graph, whose contents the
    // snapshot now names.
    let current: std::collections::HashSet<&Path> = libraries
        .externs
        .iter()
        .map(|(_, path)| path.as_path())
        .chain(libraries.dependency_files.into_iter().flatten().copied())
        .collect();
    if !relink
        .dependencies
        .iter()
        .all(|path| current.contains(path.as_path()))
    {
        return Ok(None);
    }
    let mut effective_native = options.native_link(native);
    for (name, kind) in &relink.libraries {
        let kind = match kind {
            0 => flux_hir::NativeKind::Dylib,
            1 => flux_hir::NativeKind::Static,
            2 => flux_hir::NativeKind::Framework,
            _ => return Ok(None),
        };
        effective_native.add_library(flux_hir::NativeLibrary {
            name: flux_intern::Symbol::intern(name),
            kind,
        });
    }
    let cache_symbols = relink_symbols::enabled();
    let reuse_blocks = options.jit && crate::artifact_cache::reuse_jit_blocks();
    let native_split = options.jit && crate::artifact_cache::native_split_enabled();
    let record_revisions = reuse_blocks || native_split;

    #[cfg(target_os = "macos")]
    if reuse_blocks
        && cache_symbols
        && !native_split
        && crate::artifact_cache::reuse_unchanged_image_objects()
        && let crate::artifact_cache::NativeInputs::Image {
            interpreter,
            request,
        } = &_previous_native
        && *request == crate::native_link::Request::from(&effective_native)
        && std::env::current_exe().is_ok_and(|current| current == *interpreter)
        && let Some(output_digest) = timings.time("sparse JIT relink", || {
            artifacts
                .visit_staged_objects(|path, bytes| {
                    relink_symbols::patch_image(
                        output,
                        &relink,
                        _previous_digest,
                        (path, bytes),
                        &effective_native,
                        interpreter,
                        options.timings,
                    )
                })
                .flatten()
        })
    {
        return record_relinked_output(
            output,
            &snapshot,
            relink,
            Some(_previous_native),
            Some(output_digest),
            true,
            &mut timings,
        );
    }
    let Some(objects) = timings.time("relink executable objects", || {
        prefetched
            .as_mut()
            .and_then(|reads| reads.take_executable(&relink.objects))
            .or_else(|| crate::artifact_cache::read_relink_objects(&relink.objects))
    }) else {
        return Ok(None);
    };
    // The executable was linked with the instances that the published hashes
    // identify, and those are the same.
    let shared = match relink.shared {
        Some(payload) => match specialization_object::read_linked(output, payload) {
            Some(object) => Some(object),
            None => return Ok(None),
        },
        None => None,
    };
    let ranged_read =
        cfg!(unix) && std::env::var_os("FLUX_EXPERIMENT_RELINK_OBJECT_RANGES").is_some();
    let mut reused_archives = 0;
    let mut staged_archives = 0;
    let Some(archives) = timings.time("relink dependency objects", || {
        let mut archives = Vec::with_capacity(relink.dependencies.len());
        for path in &relink.dependencies {
            if let Some(bytes) = artifacts.take_staged_objects(path) {
                archives.push((path, bytes, None));
                staged_archives += 1;
                continue;
            }
            if let Some((bytes, stamp)) = prefetched
                .as_mut()
                .and_then(|reads| reads.take_archive(path))
            {
                archives.push((path, bytes, stamp));
                reused_archives += 1;
                continue;
            }
            let (bytes, stamp) = if ranged_read {
                let Some(object) = relink_symbols::read_object(path)? else {
                    return Ok(None);
                };
                object
            } else if cache_symbols || record_revisions {
                relink_symbols::read(path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            } else {
                let bytes = std::fs::read(path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                (bytes, None)
            };
            let payload = if ranged_read {
                bytes
            } else {
                let index = crate::flib::ArchiveIndex::decode(&bytes).map_err(|e| e.to_string())?;
                let Some(object) = index.object(&bytes) else {
                    return Ok(None);
                };
                object.to_vec()
            };
            archives.push((path, payload, stamp));
        }
        Ok::<_, String>(Some(archives))
    })?
    else {
        return Ok(None);
    };
    if options.timings && reused_archives != 0 {
        eprintln!("used {reused_archives} prefetched relink archives");
    }
    if options.timings && staged_archives != 0 {
        eprintln!("used {staged_archives} validated staged relink archives");
    }
    drop(prefetched);
    let mut archive_objects = Vec::new();
    let linked = timings.time("unpack relink dependency objects", || {
        let mut linked = Vec::new();
        for (path, payload, stamp) in &archives {
            let first = linked.len();
            let objects = crate::flib::unpack_objects(payload).map_err(|e| e.to_string())?;
            linked.extend(objects.into_iter().map(|object| ((*path).clone(), object)));
            if cache_symbols || record_revisions {
                archive_objects.push((first..linked.len(), *stamp));
            }
        }
        Ok::<_, String>(linked)
    })?;
    let Some(unit_digests) = timings.time("relink dependency symbols", || {
        if cache_symbols {
            relink_symbols::matches(output, &relink, &linked, &archive_objects, options.timings)
        } else {
            Ok((dependency_symbols(&linked, None)? == relink.symbols).then(Vec::new))
        }
    })?
    else {
        return Ok(None);
    };
    let revisions = record_revisions.then(|| {
        use crate::artifact_cache::ImageObjectRevision;
        relink
            .objects
            .iter()
            .map(|(_, hash)| Some(ImageObjectRevision::Digest(*hash)))
            .chain(archive_objects.iter().flat_map(|(range, stamp)| {
                let unit_digests = &unit_digests;
                range.clone().enumerate().map(move |(unit, index)| {
                    unit_digests
                        .get(index)
                        .copied()
                        .flatten()
                        .map(ImageObjectRevision::Digest)
                        .or_else(|| stamp.map(|stamp| ImageObjectRevision::Archive(stamp, unit)))
                })
            }))
            .collect::<Vec<_>>()
    });
    let LinkedExecutable {
        warnings,
        native,
        output_digest,
    } = link_executable(
        ExecutableLink {
            output,
            target: flux_codegen::Target::host().ok_or("unsupported host target")?,
            name: &input.name,
            options,
            native: &effective_native,
            dependencies: &linked,
            objects: &objects,
            specialization: shared.as_ref(),
            image_revisions: revisions.as_deref(),
            native_ahead: None,
        },
        &mut timings,
    )?;
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if let Some(crate::artifact_cache::NativeInputs::NativeSplit(published)) = native.as_ref() {
        crate::artifact_cache::native_split::remember_relink(
            output,
            &relink,
            &archive_objects,
            published,
        );
    }
    record_relinked_output(
        output,
        &snapshot,
        relink,
        native,
        output_digest,
        reuse_blocks && cache_symbols,
        &mut timings,
    )
}

fn record_relinked_output(
    output: &Path,
    snapshot: &Snapshot,
    relink: crate::artifact_cache::Relink,
    native: Option<crate::artifact_cache::NativeInputs>,
    output_digest: Option<[u8; 32]>,
    _bind_image: bool,
    timings: &mut crate::build::Timings,
) -> Result<Option<ExecutableReuse>, String> {
    #[cfg(target_os = "macos")]
    if _bind_image && let Some(digest) = output_digest {
        // A failed record write cannot authorize a sparse relink. The
        // persisted output digest must match this proof on the next run.
        relink_symbols::remember_image(output, &relink, digest);
    }
    // A relinked output has no crate hash to reuse after expansion.
    timings.time("relink freshness record", || {
        crate::artifact_cache::record(
            output,
            output_digest,
            Some(snapshot),
            [0; 32],
            native,
            Some(relink),
            None,
        )
    })?;
    Ok(Some(ExecutableReuse::Relinked))
}

fn link_executable(
    link: ExecutableLink<'_, impl AsRef<[u8]>>,
    timings: &mut crate::build::Timings,
) -> Result<LinkedExecutable, String> {
    link_executable_with_prepared_native(link, timings, None, false, None)
}

fn link_executable_with_prepared_native(
    link: ExecutableLink<'_, impl AsRef<[u8]>>,
    timings: &mut crate::build::Timings,
    prepared: Option<crate::native_link::Prepared>,
    rebuilt_entry: bool,
    _root_bridge: Option<(String, [u8; 32])>,
) -> Result<LinkedExecutable, String> {
    debug_assert!(!rebuilt_entry || link.specialization.is_some());
    if link.options.jit {
        let interpreter = std::env::current_exe().map_err(|e| e.to_string())?;
        let native_image = crate::artifact_cache::NativeInputs::Image {
            interpreter: interpreter.clone(),
            request: link.native.into(),
        };
        let (output_digest, native) = timings.time("jit image", || {
            with_executable_inputs(&link, |inputs| {
                let image = if crate::artifact_cache::reuse_jit_blocks() {
                    flux_codegen::jit::Image::padded(inputs, link.native, &interpreter)?
                } else {
                    flux_codegen::jit::Image::new(inputs, link.native, &interpreter)?
                };
                let revisions = link.image_revisions.and_then(|objects| {
                    use crate::artifact_cache::ImageObjectRevision;
                    let mut revisions = objects.to_vec();
                    if inputs.len() == objects.len() + 1
                        && link.specialization.is_none()
                        && inputs
                            .get(link.objects.len())
                            .is_some_and(|input| input.name == "flux-builtins")
                    {
                        let checksum = crate::builtins::object_hash(link.options.optimized())
                            .and_then(|bytes| bytes.try_into().ok());
                        revisions.insert(
                            link.objects.len(),
                            checksum.map(ImageObjectRevision::Builtins),
                        );
                    }
                    (revisions.len() == inputs.len()).then_some(revisions)
                });
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                if !link.options.optimized()
                    && let Some(native) = crate::artifact_cache::native_split::write(
                        inputs,
                        link.output,
                        link.native,
                        revisions.as_deref(),
                        link.options.timings,
                    )
                {
                    return Ok((
                        None,
                        Some(crate::artifact_cache::NativeInputs::NativeSplit(native)),
                    ));
                }
                crate::artifact_cache::write_jit_image(
                    &image,
                    link.output,
                    link.options.timings,
                    revisions.as_deref(),
                )
                .map(|digest| (digest, Some(native_image)))
            })
        })?;
        return Ok(LinkedExecutable {
            warnings: Vec::new(),
            native,
            output_digest,
        });
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if !link.options.optimized()
        && let Some(specializations) = link.specialization
        && crate::artifact_cache::native_root_enabled()
        && let Some(published) = timings.time("native root split", || {
            with_executable_inputs(&link, |inputs| {
                use crate::artifact_cache::ImageObjectRevision;

                let roots = link.objects.len();
                let (graph, payload) = specializations.revisions();
                let mut revisions = vec![None; roots];
                if inputs
                    .get(roots)
                    .is_some_and(|input| input.name == "flux-builtins")
                {
                    revisions.push(
                        crate::builtins::object_hash(false)
                            .and_then(|bytes| bytes.try_into().ok())
                            .map(ImageObjectRevision::Builtins),
                    );
                }
                // The graph key covers the validated object checksums in
                // archive order, including each archive's unit layout.
                revisions.extend(
                    (0..link.dependencies.len())
                        .map(|index| Some(ImageObjectRevision::DependencyGraph(graph, index))),
                );
                let edited_dependency = if rebuilt_entry
                    && std::env::var_os("FLUX_EXPERIMENT_ENTRY_LINK").is_some()
                    && stable_library_units(link.options)
                    && let Some((path, _)) = link.dependencies.last()
                {
                    // All units of the last archive are contiguous in link order.
                    let count = link
                        .dependencies
                        .iter()
                        .rev()
                        .take_while(|(p, _)| p == path)
                        .count();
                    Some(revisions.len() - count..revisions.len())
                } else {
                    None
                };
                revisions.extend(
                    (0..inputs.len() - revisions.len())
                        .map(|index| Some(ImageObjectRevision::Specializations(payload, index))),
                );
                crate::artifact_cache::native_split::write_root(
                    inputs,
                    link.output,
                    link.native,
                    (roots, _root_bridge),
                    edited_dependency,
                    &revisions,
                    link.options.timings,
                )
            })
        })
    {
        return Ok(LinkedExecutable {
            warnings: Vec::new(),
            native: Some(crate::artifact_cache::NativeInputs::NativeSplit(published)),
            output_digest: None,
        });
    }
    link_native_executable(link, timings, prepared)
}

fn link_native_executable(
    link: ExecutableLink<'_, impl AsRef<[u8]>>,
    timings: &mut crate::build::Timings,
    prepared: Option<crate::native_link::Prepared>,
) -> Result<LinkedExecutable, String> {
    let phase = if prepared.is_some() {
        "link with resolved native inputs"
    } else {
        "link"
    };
    let prepared = prepared.or_else(|| {
        (link.target == flux_codegen::Target::Aarch64AppleDarwin)
            .then(|| {
                timings.time("native link inputs before", || match link.native_ahead {
                    Some(ahead) => ahead.inputs(link.native),
                    None => crate::native_link::load(link.native),
                })
            })
            .flatten()
    });
    let (warnings, native) = if let Some(prepared) = prepared {
        let crate::native_link::Prepared { resolved, snapshot } = prepared;
        let sdk = resolved.sdk().to_owned();
        let is_fresh = || snapshot.is_fresh_in(&sdk);
        // The link reads only the loaded files. They are compared with the
        // paths again beside it, and before the executable is recorded.
        let (warnings, fresh) = std::thread::scope(|scope| {
            let check = std::thread::Builder::new()
                .spawn_scoped(scope, is_fresh)
                .ok();
            let warnings = timings.time(phase, || {
                with_executable_inputs(&link, |inputs| resolved.write(inputs, link.output))
            });
            let fresh = timings.time("native link inputs after", || match check {
                Some(check) => check.join().expect("native input check panicked"),
                None => is_fresh(),
            });
            (warnings, fresh)
        });
        (
            warnings.map_err(|e| e.to_string())?,
            fresh.then_some(snapshot),
        )
    } else {
        let native_before = timings.time("native link inputs before", || {
            crate::native_link::Snapshot::capture(link.native).ok()
        });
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
        let native = timings.time("native link inputs after", || {
            stable_native(link.native, &consumed_native, native_before)
        });
        (warnings, native)
    };
    // A whole program's summaries were stored, and unused units removed,
    // beside the link.
    crate::backend_units::finish_caches();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if !link.options.optimized()
        && link.specialization.is_some()
        && crate::artifact_cache::native_root_enabled()
        && let Some(snapshot) = &native
    {
        crate::artifact_cache::native_split::remember_root_exports(
            link.output,
            link.native,
            link.objects.len(),
            snapshot,
        );
    }
    Ok(LinkedExecutable {
        warnings,
        native: native.map(crate::artifact_cache::NativeInputs::Linked),
        output_digest: None,
    })
}

/// How many of a compilation's indexed function chunks and data value
/// groups were read, each with their total.
fn dependency_reads(mir: &flux_mir::FileMir) -> [(usize, usize); 2] {
    [
        mir.deferred_functions.chunk_counts(),
        mir.deferred_value_group_counts(),
    ]
}

fn prepare_semantics(
    state: &mut DependencyState,
) -> Result<(flux_ty::flib::LoadedTypes, ImportedMir), String> {
    let loaded = prepare_types(state)?;
    let imported = prepare_mir(state, Some(loaded.signatures()))?;
    Ok((loaded, imported))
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
    if state.mir.deferred_closure_group_counts().1 > 0 {
        state.sigs.freeze();
    }
    flux_ty::flib::LoadedTypes::from_metadata(
        &state.items,
        std::mem::take(&mut state.sigs),
        &loaded_metadata,
    )
    .map_err(|e| e.to_string())
}

fn prepare_mir(
    state: &mut DependencyState,
    signatures: Option<&flux_ty::Signatures>,
) -> Result<ImportedMir, String> {
    let mut imported = if let Some(suite) = crate::builtins::active() {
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
    .map_err(|e| e.to_string())?;
    if imported.needs_closure_validation()
        && let Some(sigs) = signatures
    {
        state.items.freeze_most();
        imported.pin_validation(
            std::sync::Arc::new(state.items.clone()),
            std::sync::Arc::new(sigs.clone()),
        );
    }
    Ok(imported)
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
pub fn crate_identities(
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
            let identity = crate::flib::digest(&e.into_bytes());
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

fn stable_library_units(options: BuildOptions) -> bool {
    crate::backend_units::reuse_library_units(options.object_options())
        && std::env::var_os("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS").is_some()
}

fn stable_library_symbols(
    input: &SourceInput,
    options: BuildOptions,
    kind: CrateType,
    capability: Capability,
) -> bool {
    kind == CrateType::Lib
        && capability == Capability::Object
        && input.host_macros.is_none()
        && stable_library_units(options)
        && package(input).is_some()
}

/// Whether an executable compiles as one program, from the MIR of its
/// libraries and not from their objects. Release builds do, and so does a
/// program with native link inputs.
///
/// The object of an optimized library holds every function that the library
/// offers, and the executable waits for all of them. A program uses few: a
/// clean release build of 25 benchmark kernels took 2.76 s from objects and
/// 1.11 s as one program, and the kernels ran as fast. Six executables that
/// share their libraries took 7.2 s and 4.0 s, so the choice does not depend
/// on how many there are. Without optimization, objects make a build after an
/// edit cheaper: 0.12 s and 0.18 s.
pub fn whole_program(native: &flux_codegen::NativeLink, options: BuildOptions) -> bool {
    (options.release() || *native != Default::default())
        && !experimental_native_mode().is_some_and(|mode| mode == "separate" || mode == "cutoff")
}

fn backend_units(
    options: BuildOptions,
    kind: CrateType,
    whole_program: bool,
) -> Result<std::num::NonZeroUsize, String> {
    if whole_program {
        let program = crate::backend_units::Program::Whole { lto: options.lto };
        program.units(options.codegen_units, options.release())
    } else {
        crate::backend_units::count(kind == CrateType::Bin && options.fast_build)
    }
}

fn native_function_symbols(
    objects: &[(std::path::PathBuf, impl AsRef<[u8]>)],
) -> Result<std::collections::HashSet<String>, String> {
    use object::{Object, ObjectSymbol};

    let mut defined = std::collections::HashSet::new();
    for (path, bytes) in objects {
        let object = object::File::parse(bytes.as_ref()).map_err(|error| {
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
    let whole_program = kind == CrateType::Bin
        && capability == Capability::Object
        && whole_program(native, options);
    // A checked crate links nothing, and its freshness check does not know
    // the native link request.
    let unlinked = flux_codegen::NativeLink::default();
    let native = if capability == Capability::Metadata {
        &unlinked
    } else {
        native
    };
    let mut effective_native = options.native_link(native);
    if kind == CrateType::Lib || capability == Capability::Metadata {
        // `strip` acts on an executable's link, so it must not rebuild these.
        effective_native.strip_symbols = false;
    }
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

    let builtin_object = crate::builtins::object_hash(options.optimized()).map(<[u8]>::to_vec);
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
    encode(options.compact_debug().encode(&mut e))?;
    if kind == CrateType::Bin
        && capability == Capability::Object
        && !whole_program
        && crate::backend_units::small_jit_executable_units(options)
    {
        encode("small-jit-executable-units".encode(&mut e))?;
    }
    encode(
        backend_units(options, kind, whole_program)?
            .get()
            .encode(&mut e),
    )?;
    encode(options.debug_assertions().encode(&mut e))?;
    encode(options.panic_strategy.encode(&mut e))?;
    // Libraries are the same either way.
    encode((kind == CrateType::Bin && options.jit).encode(&mut e))?;
    encode((whole_program && options.lto).encode(&mut e))?;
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
    if kind == CrateType::Lib
        && capability == Capability::Object
        && crate::backend_units::reuse_library_units(options.object_options())
    {
        encode("library-unit-cache-v1".encode(&mut e))?;
    }
    encode(input.immutable_source.encode(&mut e))?;
    if defers_shared_instances(input, options, kind, capability) {
        encode("deferred-shared-instances-v1".encode(&mut e))?;
    }
    if stable_library_symbols(input, options, kind, capability) {
        encode("stable-library-symbols-v1".encode(&mut e))?;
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
    artifacts: &crate::flib::semantic::FreshArtifacts,
) -> Result<bool, String> {
    crate::read_ahead::note(crate::read_ahead::Artifact::Library, output);
    let Ok(artifact) = artifacts.read(output) else {
        return Ok(false);
    };
    // Avoid resolving the whole graph just to reject it. Only this request
    // knows which published interfaces it replaced at these paths.
    if metadata_only
        && let Some(files) = libraries.dependency_files
        && artifacts
            .independent
            .superseded(files, artifact.dependency_hashes())
    {
        if options.timings {
            eprintln!("dependency changed since checking {}", input.name);
        }
        return Ok(false);
    }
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

pub fn built_library_source_changed(input: &SourceInput, output: &Path) -> bool {
    crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_SKIP_STALE_LIBRARY_ARCHIVE").is_some()
        && check_bodies::built_source_changed(&input.file, output)
}

/// The output of the last full source check that can admit an isolated edit.
pub fn delta_output() -> Option<std::path::PathBuf> {
    check_delta::retained_output()
}

/// Checks a body against the successful check of the same inputs.
/// The package driver must check the remaining crates' freshness before
/// accepting the result, as this path has no updated dependency archive.
pub use check_delta::{AddedFunction, Edit as CheckEdit, remember_executable_addition};

pub fn check_addition_delta(
    output: &Path,
    options: BuildOptions,
    added: &AddedFunction,
    declaration: &str,
) -> Option<crate::flib::freshness::Snapshot> {
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy).ok()?;
    check_delta::check_addition(output, added, declaration, options.timings)
}

pub fn check_body_delta(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    kind: CrateType,
    artifacts: &semantic::FreshArtifacts,
    pending_proof: Option<&semantic::CheckedArtifacts>,
) -> Option<CheckEdit> {
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy).ok()?;
    check_delta::check(input, output, libraries, pending_proof, |cached| {
        options.validate()?;
        let builtins = semantic::embedded_hashes()?;
        let resolved = cached
            .is_none()
            .then(|| read_dependency_identities(libraries, artifacts, &builtins))
            .transpose()?;
        if options.timings && cached.is_some() {
            eprintln!("reused checked dependency identities");
        }
        let identities = cached.or(resolved.as_ref()).expect("dependency identities");
        let freshness = freshness_inputs(
            input,
            options,
            libraries,
            kind,
            &Default::default(),
            true,
            (builtins, identities),
        )?;
        Ok((freshness, resolved))
    })
}

/// Makes a verified executable available if its compiler and inputs still match.
pub fn ensure_binary_fresh(
    input: &SourceInput,
    output: &Path,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    native: &flux_codegen::NativeLink,
    artifacts: &crate::flib::semantic::FreshArtifacts,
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
    crate::artifact_cache::ensure_fresh(output, &config, &dependencies, input.environment.as_ref())
}

/// A crate's freshness configuration, its dependency hashes, and how many
/// leading ones are published hashes rather than contents.
type FreshnessInputs = (Vec<u8>, Vec<[u8; 32]>, usize);

pub fn freshness_configuration(
    input: &SourceInput,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    kind: CrateType,
    native: &flux_codegen::NativeLink,
    metadata_only: bool,
    artifacts: &crate::flib::semantic::FreshArtifacts,
) -> Result<FreshnessInputs, String> {
    options.validate()?;
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy)?;
    let builtins = semantic::embedded_hashes()?;
    let identities = read_dependency_identities(libraries, artifacts, &builtins)?;
    freshness_inputs(
        input,
        options,
        libraries,
        kind,
        native,
        metadata_only,
        (builtins, &identities),
    )
}

fn read_dependency_identities(
    libraries: ExternalLibraries<'_>,
    artifacts: &semantic::FreshArtifacts,
    builtins: &[[u8; 32]],
) -> Result<semantic::DependencyIdentities, String> {
    let paths: Vec<_> = libraries
        .externs
        .iter()
        .map(|(_, path)| path.clone())
        .collect();
    artifacts.dependencies(&paths, builtins, libraries.dependency_files)
}

fn freshness_inputs(
    input: &SourceInput,
    options: BuildOptions,
    libraries: ExternalLibraries<'_>,
    kind: CrateType,
    native: &flux_codegen::NativeLink,
    metadata_only: bool,
    (mut dependencies, identities): (Vec<[u8; 32]>, &semantic::DependencyIdentities),
) -> Result<FreshnessInputs, String> {
    // An executable links its dependencies' code, which can change while
    // their interfaces stay the same.
    let contents = (kind == CrateType::Bin && !metadata_only).then(|| {
        let mut contents = dependencies.clone();
        contents.extend_from_slice(&identities.contents);
        contents
    });
    dependencies.extend_from_slice(&identities.ordered);
    let published = dependencies.len();
    dependencies.extend(contents.into_iter().flatten());
    let aliases: Vec<_> = libraries
        .externs
        .iter()
        .zip(identities.explicit.iter().copied())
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

// A crate without a package can derive TypeId from an artifact hash,
// which differs between checked and linkable artifacts.
fn package_dependencies(items: &flux_hir::ItemTree, dependencies: &[semantic::Dependency]) -> bool {
    dependencies.iter().all(|dependency| {
        let data = &items.crates[dependency.krate.0 as usize];
        data.root.into_raw() < items.core.modules || data.package.is_some()
    })
}

struct CheckedSource<'a> {
    dependency_key: Option<check_dependencies::Key>,
    artifact: semantic::Resolved,
    path: &'a Path,
    configuration: Vec<u8>,
    dependencies: Vec<[u8; 32]>,
}

fn checked_source<'a>(
    input: &SourceInput,
    options: BuildOptions,
    kind: CrateType,
    cache: Option<&semantic::FreshArtifacts>,
    checked: &CheckedArtifact<'a>,
    native: &semantic::DependencyInputs,
) -> Option<CheckedSource<'a>> {
    crate::flib::time("checked artifact probe", || {
        let cache = cache?;
        let artifact = cache
            .read_resolved(checked.path, semantic::ArchiveRead::Metadata)
            .ok()?;
        let builtin_hashes = semantic::embedded_hashes().ok()?;
        let paths: Vec<_> = checked
            .externs
            .iter()
            .map(|(_, path)| path.clone())
            .collect();
        let (dependencies, roots) = checked
            .fingerprints
            .resolve(&paths, &builtin_hashes, &checked.files, cache)
            .ok()?;
        if !native.same_front_end((&dependencies, &roots)) {
            return None;
        }
        let aliases: Vec<_> = checked
            .externs
            .iter()
            .zip(&roots)
            .map(|((alias, _), &hash)| (alias.clone(), hash))
            .collect();
        let configuration = configuration(
            input,
            options,
            kind,
            Capability::Metadata,
            &aliases,
            &Default::default(),
            MacroFreshness::Cargo,
        )
        .ok()?;
        Some(CheckedSource {
            dependency_key: (kind == CrateType::Bin && !dependencies.is_empty()).then(|| {
                check_dependencies::Key::for_check(
                    semantic::DependencyInputs::checked_checksums(&dependencies),
                    true,
                )
            }),
            artifact,
            path: checked.path,
            configuration,
            dependencies: builtin_hashes
                .into_iter()
                .chain(dependencies.iter().map(|dependency| dependency.hash()))
                .collect(),
        })
    })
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
            lto: false,
            strip: None,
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
