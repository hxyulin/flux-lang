//! Dependency loading and retention for a single compiler request.
use super::*;
/// Whether managed graphs read dependency MIR on first use. A compiler built
/// with debug assertions verifies all of it while loading, unless
/// `FLUX_DEFER_DEPENDENCY_MIR` asks for what a release compiler does.
pub(super) fn defers_dependency_mir() -> bool {
    !cfg!(debug_assertions) || std::env::var_os("FLUX_DEFER_DEPENDENCY_MIR").is_some()
}

pub(super) struct CompileMode {
    pub(super) kind: CrateType,
    pub(super) options: BuildOptions,
    pub(super) metadata_only: bool,
    pub(super) check: bool,
    pub(super) checked_only: bool,
    pub(super) whole_program: bool,
    pub(super) link_dependency_objects: bool,
    pub(super) capability: Capability,
    pub(super) defer_functions: bool,
    pub(super) retain_build_dependencies: bool,
    pub(super) native_producer: bool,
    pub(super) defer_closures: bool,
    /// An executable can continue the graph that its package library loaded.
    pub(super) native_prefix: bool,
    pub(super) defer_link_closures: bool,
    pub(super) build_prefix: bool,
    pub(super) archive_read: semantic::ArchiveRead,
    pub(super) workers: usize,
    pub(super) overlap: bool,
    pub(super) units: std::num::NonZeroUsize,
    pub(super) cache_specializations: bool,
    /// The kept object also has the instances that the executable shares.
    pub(super) keep_shared: bool,
    pub(super) retain_shared: bool,
    pub(super) native_snapshot: bool,
    pub(super) retain_native_dependencies: bool,
    pub(super) retain_checked_build: bool,
}

impl CompileMode {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        input: &SourceInput,
        output: &Path,
        options: BuildOptions,
        kind: CrateType,
        metadata_only: bool,
        check: bool,
        libraries: ExternalLibraries<'_>,
        native: &flux_codegen::NativeLink,
    ) -> Result<Self, String> {
        // A checked executable is recorded like a metadata-only library: it
        // links nothing and depends only on its dependencies' interfaces.
        let checked_only = kind == CrateType::Bin && metadata_only;
        let whole_program =
            kind == CrateType::Bin && !metadata_only && whole_program(native, options);
        let link_dependency_objects = kind == CrateType::Bin && !whole_program && !metadata_only;
        let capability = if metadata_only {
            Capability::Metadata
        } else {
            Capability::Object
        };
        // Standalone inputs keep eager verification. Managed graphs decode a
        // dependency's function records when something first uses them.
        let defer_functions = defers_dependency_mir()
            && libraries.dependency_files.is_some()
            && libraries.cache.is_some();
        let retain_build_dependencies = kind == CrateType::Lib
            && !metadata_only
            && defer_functions
            && !options.optimized()
            && std::env::var_os("FLUX_EXPERIMENT_BUILD_DEPENDENCIES").is_some();
        let native_deferred = defer_functions
            && (checked_only || !metadata_only)
            && debug_specializations(options)
            && std::env::var_os("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES").is_some();
        // The package library must use the same MIR loading mode as the binary.
        // It still reads metadata only, including the native requirements.
        let native_producer = native_deferred
            && retain_build_dependencies
            && libraries
                .cache
                .is_some_and(|cache| cache.prefix_producer(output));
        // Closure bodies follow the functions: a job that links no dependency
        // objects reads a dependency's closures when it first reaches one.
        let defer_closures =
            (defer_functions && (metadata_only || !link_dependency_objects)) || native_producer;
        let native_prefix = link_dependency_objects && native_deferred;
        let defer_link_closures = link_dependency_objects
            && defer_functions
            && std::env::var_os("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES")
                .is_none_or(|value| value != "0");
        // An unoptimized program and a library that it uses load their common
        // dependencies the same way, so the executable can start from the
        // library's loaded graph.
        let build_prefix = !check
            && !options.optimized()
            && (defer_closures && (whole_program || kind == CrateType::Lib) || defer_link_closures);
        let split_archives = kind == CrateType::Bin
            && defer_functions
            && std::env::var_os("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES").is_some();
        let archive_read = if (kind == CrateType::Lib || checked_only) && defer_functions {
            ArchiveRead::Metadata
        } else if link_dependency_objects && split_archives {
            ArchiveRead::SplitObjects
        } else {
            ArchiveRead::Full
        };
        let workers = crate::backend_workers::limit().get();
        let overlap = defer_functions
            && !libraries.externs.is_empty()
            && workers > 1
            && crate::builtins::needs_activation();
        let units = backend_units(options, kind, whole_program)?;
        let cache_specializations = cache_specializations(options, kind, libraries)
            && !metadata_only
            && link_dependency_objects
            && units.get() == 1
            && native_cutoff_enabled();
        let keep_shared = cache_specializations && keeps_shared_instances(options);
        // The daemon links the next edit against the graph of this build.
        let retain_shared = keep_shared && crate::session::daemon_serving();
        let native_snapshot = native_deferred
            && split_archives
            && units.get() == 1
            && crate::session::daemon_serving()
            && std::env::var_os("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES").is_some();
        let retain_native_dependencies = cache_specializations && native_snapshot;
        let retain_checked_build = input.host_macros.is_none()
            && ((retain_build_dependencies
                && crate::session::daemon_serving()
                && std::env::var_os("FLUX_EXPERIMENT_CHECKED_BUILD").is_some())
                || (retain_native_dependencies
                    && debug_specializations(options)
                    && std::env::var_os("FLUX_EXPERIMENT_CHECKED_EXECUTABLE").is_some()));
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
            retain_build_dependencies,
            native_producer,
            defer_closures,
            native_prefix,
            defer_link_closures,
            build_prefix,
            archive_read,
            workers,
            overlap,
            units,
            cache_specializations,
            keep_shared,
            retain_shared,
            native_snapshot,
            retain_native_dependencies,
            retain_checked_build,
        })
    }
}

pub(super) struct LoadedDependencies<'a> {
    pub(super) state: DependencyState,
    pub(super) deferred: Option<semantic::DependencyInputs>,
    pub(super) checked_dependencies: Vec<u8>,
    pub(super) checked_identities: usize,
    pub(super) all_linkable: bool,
    pub(super) recheck: Recheck,
    pub(super) prior_content: Option<[u8; 32]>,
    pub(super) specialization_checksums: Option<Vec<u8>>,
    pub(super) demand_inputs: Option<semantic::DependencyInputs>,
    /// What an object of shared instances is built from.
    pub(super) shared_inputs: Option<std::sync::Arc<semantic::DependencyInputs>>,
    /// The part of the graph of `shared_inputs` that a library already loaded.
    pub(super) shared_prefix: Option<semantic::ImportPrefix>,
    pub(super) check_dependencies: Option<CheckDependencies>,
    pub(super) body_checksums: Option<Vec<u8>>,
    pub(super) delta_checksum: Option<Vec<u8>>,
    pub(super) checked_source: Option<CheckedSource<'a>>,
    pub(super) deferred_probe: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn load_dependency_stage<'a>(
    input: &SourceInput,
    output: &Path,
    pipeline_directory: Option<&Path>,
    mode: &CompileMode,
    libraries: ExternalLibraries<'_>,
    stale_source: bool,
    publish: bool,
    projected_source: Option<&str>,
    checked_artifact: Option<&CheckedArtifact<'a>>,
    timings: &mut crate::build::Timings,
) -> Result<LoadedDependencies<'a>, String> {
    let CompileMode {
        kind,
        options,
        metadata_only,
        check,
        checked_only,
        link_dependency_objects,
        defer_functions,
        retain_build_dependencies,
        native_producer,
        defer_closures,
        native_prefix,
        defer_link_closures,
        build_prefix,
        archive_read,
        workers,
        overlap,
        cache_specializations,
        keep_shared,
        retain_shared,
        native_snapshot,
        retain_native_dependencies,
        retain_checked_build,
        ..
    } = *mode;
    let projecting = projected_source.is_some();
    let externs = libraries.externs;
    let paths: Vec<_> = externs.iter().map(|(_, path)| path.clone()).collect();
    let dependency_phase = if overlap {
        "built-ins and dependency artifact load"
    } else {
        crate::builtins::activate_selected()?;
        "dependency artifact load"
    };
    timings.time(dependency_phase, || {
        let load = |state: Option<DependencyState>,
                    dependencies: semantic::DependencyInputs,
                    early: Option<semantic::EarlyBatch<'_>>| {
            let all_linkable = dependencies.all_linkable(pipeline_directory);
            let mut checked_dependencies = Vec::new();
            let mut identities = 0;
            if (kind == CrateType::Lib || checked_only)
                && libraries.dependency_files.is_some()
                && input.host_macros.is_none()
                && let Some(root) = projected_source
                    .map(|text| crate::flib::digest(text.as_bytes()))
                    .or_else(|| {
                        std::fs::read(&input.file)
                            .ok()
                            .map(|root| crate::flib::digest(&root))
                    })
            {
                checked_dependencies = dependencies.identities();
                if !checked_dependencies.is_empty() {
                    checked_dependencies.extend_from_slice(&root);
                    identities = checked_dependencies.len();
                    checked_dependencies.extend_from_slice(&dependencies.checksums());
                }
            }
            let (recheck, exact, prior_content) = if stale_source || checked_dependencies.is_empty()
            {
                (Recheck::Full, false, None)
            } else {
                semantic::reusable_library(
                    output,
                    &checked_dependencies,
                    identities,
                    libraries.cache,
                    ArchiveRead::Metadata,
                )
                .ok()
                .filter(|(manifest, ..)| metadata_only || manifest.linkable)
                .map_or(
                    (Recheck::Full, false, None),
                    |(manifest, recheck, exact)| (recheck, exact, Some(manifest.content)),
                )
            };
            let specialization_checksums = (cache_specializations && all_linkable).then(|| {
                let checksums = dependencies.checksums();
                // Without dependencies the instances come from the built-ins.
                match crate::builtins::payload_checksum() {
                    Some(builtins) if keep_shared && checksums.is_empty() => builtins.to_vec(),
                    _ => checksums,
                }
            });
            // Changed dependency metadata is loaded, and so validated, up
            // front, even when its interface leaves this crate's check valid.
            let defer_ir = recheck != Recheck::Full && exact;
            let body_delta = check && check_delta::enabled();
            let native_key = specialization_checksums
                .as_deref()
                .filter(|checksums| {
                    retain_shared
                        || retain_native_dependencies
                            && specialization_object::Cache::matches_demand(
                                output, checksums, options,
                            )
                })
                .and_then(|checksums| {
                    check_dependencies::Key::for_native_daemon(
                        &dependencies,
                        checksums,
                        defer_link_closures,
                    )
                });
            let native_graph = native_key.is_some();
            let mut probe = checked_artifact.filter(|_| {
                !metadata_only
                    && !projecting
                    && match kind {
                        CrateType::Lib => {
                            !output.is_file()
                                || std::env::var_os("FLUX_EXPERIMENT_PROMOTE_EDITED_LIBRARIES")
                                    .is_some()
                        }
                        CrateType::Bin => cache_specializations && all_linkable,
                    }
                    && crate::builtins::has_staged_libraries()
            });
            let key = native_key.or_else(|| {
                ((check || retain_build_dependencies) && !defer_ir)
                    .then(|| {
                        check_dependencies::Key::for_daemon(
                            &dependencies,
                            body_delta || retain_checked_build,
                            defer_closures,
                        )
                    })
                    .flatten()
            });
            // The demand header can match an earlier build even when the
            // native slot now holds the checked graph for the next link.
            let cached = key.as_ref().and_then(|key| key.reuse(&dependencies.roots));
            let checked_source = if native_graph && cached.is_some() && retain_checked_build {
                None
            } else {
                probe.take().and_then(|checked| {
                    checked_source(
                        input,
                        options,
                        kind,
                        libraries.cache,
                        checked,
                        &dependencies,
                    )
                })
            };
            let keep_dependencies = publish
                && key.as_ref().is_some_and(|key| {
                    native_graph
                        || libraries.cache.map_or_else(
                            || check || output.is_file(),
                            |cache| {
                                cache.keep_dependency_snapshot(check, output, key.only_builtins())
                            },
                        )
                });
            let retain_checked_source = libraries
                .cache
                .is_none_or(|cache| cache.retain_checked_source(output));
            let delta_checksum = (body_delta && keep_dependencies && retain_checked_source)
                .then(|| dependencies.checksums());
            // A debug rebuild can establish the checked snapshot for the
            // next edit even when the daemon has only received build requests.
            let body_checksums = (libraries.cache.is_some()
                && crate::session::daemon_serving()
                && (check && retain_checked_source
                    || check_bodies::retains(&input.file)
                    || retain_checked_build && output.is_file()))
            .then(crate::builtins::payload_checksum)
            .flatten()
            .map(|builtins| {
                let checksums = dependencies.checksums();
                if checksums.is_empty() {
                    builtins.to_vec()
                } else {
                    checksums
                }
            });
            let checked_graph = checked_source.as_ref().and_then(|source| {
                if !retain_native_dependencies || cached.is_some() {
                    return None;
                }
                let key = source.dependency_key.as_ref()?;
                let (mut state, types, imports) = key.reuse(&dependencies.roots)?;
                if !package_dependencies(&state.items, &state.dependencies) {
                    return None;
                }
                dependencies.attach_native_objects(&mut state, &source.dependencies)?;
                state.sigs = types.signatures().fork_for_extension();
                Some((state, imports.mir))
            });
            let mut shared_prefix = None;
            let (state, check_dependencies) = if let Some((state, mir)) = checked_graph {
                if options.timings {
                    eprintln!("reused checked dependency graph for {}", input.name);
                }
                // A demand hit normally retains the native imports. Preserve
                // their identity across body edits even if we got them from
                // the check instead of decoding the native archives.
                let retain = retain_checked_build
                    && (native_graph || crate::artifact_cache::early_root_split());
                let promoted = CheckDependencies::CheckedForLink {
                    imports: mir,
                    retain,
                };
                (state, Some(promoted))
            } else if let Some((mut state, types, mir)) = cached {
                if native_graph {
                    state.objects = dependencies.native_objects()?;
                }
                if options.timings {
                    let phase = if native_graph {
                        "native build"
                    } else if check {
                        "check"
                    } else {
                        "build"
                    };
                    eprintln!("reused {phase} dependencies for {}", input.name);
                }
                (state, Some(CheckDependencies::Cached(types, mir)))
            } else {
                let ahead = (defer_functions && defer_closures && !defer_ir)
                    .then(|| crate::compile_ahead::take_dependencies(output, &dependencies))
                    .flatten();
                let mut state = if let Some(state) = ahead {
                    if options.timings {
                        eprintln!("used built-ins loaded ahead for {}", input.name);
                        eprintln!("used dependencies loaded ahead for {}", input.name);
                    }
                    state
                } else if (check || native_prefix || build_prefix)
                    && !defer_ir
                    && let Some(mut prefix) = libraries
                        .cache
                        .and_then(|cache| cache.take_import_prefix(output, &dependencies))
                {
                    let count = prefix.archives();
                    if options.timings {
                        let mode = if check {
                            "checked"
                        } else if native_prefix {
                            "native"
                        } else {
                            "loaded"
                        };
                        eprintln!(
                            "reused {count} {mode} dependency archives for {}",
                            input.name
                        );
                    }
                    if keep_shared {
                        // Only the object of shared instances needs to know
                        // what the dependencies' objects require.
                        shared_prefix = prefix.fork();
                        prefix.only_count_requirements();
                    }
                    let mut extended = prefix.load_suffix(
                        &dependencies,
                        defer_functions,
                        defer_closures || defer_link_closures,
                    )?;
                    if defer_link_closures {
                        // The library already decoded the native requirements
                        // but did not collect any of the linker's inputs.
                        extended.objects = dependencies.native_objects()?;
                    }
                    extended
                } else {
                    let mut state = match state {
                        Some(state) => state,
                        None => {
                            crate::builtins::activate_selected()?;
                            crate::flib::time(
                                "dependency state initialization",
                                DependencyState::new,
                            )?
                        }
                    };
                    // An object of shared instances covers the requirements.
                    state.count_requirements = keep_shared;
                    if checked_only
                        && defer_closures
                        && !defer_ir
                        && keep_dependencies
                        && output.is_file()
                    {
                        state.load_incremental_check(&dependencies, options.timings)?
                    } else if defer_closures {
                        state.load_deferred_inputs(
                            &dependencies,
                            defer_ir,
                            defer_functions,
                            early,
                        )?
                    } else if defer_link_closures && !defer_ir {
                        state.load_link_inputs(&dependencies, early)?
                    } else {
                        state.load_inputs(
                            &dependencies,
                            defer_ir,
                            defer_functions,
                            link_dependency_objects,
                            early,
                        )?
                    }
                };
                if (((check || native_producer) && key.is_some()) || (build_prefix && !defer_ir))
                    && let Some(cache) = libraries.cache
                {
                    cache.save_import_prefix(output, &dependencies, &mut state);
                }
                // Preserve the edited library's snapshot and body cache. The
                // executable can still pass its imports to the next link.
                let retained = key.and_then(|key| {
                    let retention = if keep_dependencies {
                        check_dependencies::Retention::Normal
                    } else if checked_only
                        && check
                        && native_snapshot
                        && publish
                        && output.is_file()
                        && std::env::var_os("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES").is_some()
                    {
                        check_dependencies::Retention::PendingLink
                    } else {
                        return None;
                    };
                    Some(CheckDependencies::Load(key, retention))
                });
                (state, retained)
            };
            let body_checksums = body_checksums.map(|exact| {
                if std::env::var_os("FLUX_EXPERIMENT_FRONT_END_KEYS").is_none()
                    || !package_dependencies(&state.items, &state.dependencies)
                {
                    return exact;
                }
                // Non-package crates can derive TypeId from the artifact hash.
                // The relaxed key requires the stable package-based identity.
                dependencies
                    .experimental_front_end_checksums()
                    .unwrap_or(exact)
            });
            let (deferred, demand_inputs, shared_inputs) = if defer_ir {
                (Some(dependencies), None, None)
            } else if keep_shared {
                let shared = specialization_checksums.is_some().then_some(dependencies);
                (None, None, shared.map(std::sync::Arc::new))
            } else {
                // A daemon retaining native inputs can also relink smaller
                // graphs when a library edit leaves the requirements intact.
                let demand = specialization_checksums.is_some()
                    && (native_graph
                        || large_specialization_graph(&state)
                        || retain_native_dependencies && !state.required_instances.is_empty());
                (None, demand.then_some(dependencies), None)
            };
            Ok::<_, String>(LoadedDependencies {
                state,
                deferred,
                checked_dependencies,
                checked_identities: identities,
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
                deferred_probe: probe.is_some(),
            })
        };
        if defer_functions && crate::compile_ahead::loads_dependencies(output) {
            let known = semantic::embedded_hashes()?;
            let dependencies = semantic::DependencyInputs::resolve(
                &paths,
                &known,
                libraries.dependency_files,
                libraries.cache,
                archive_read,
            )?;
            let loaded = load(None, dependencies, None);
            crate::builtins::activate_selected()?;
            return loaded;
        }
        if defer_functions && let Some(state) = crate::compile_ahead::take_state() {
            if options.timings {
                eprintln!("used built-ins loaded ahead for {}", input.name);
            }
            let loaded = crate::backend_workers::with_limit(workers.max(2) - 1, || {
                let dependencies = state.resolve(
                    &paths,
                    libraries.dependency_files,
                    libraries.cache,
                    archive_read,
                )?;
                load(Some(state), dependencies, None)
            });
            crate::builtins::activate_selected()?;
            return loaded;
        }
        if !overlap {
            if (check || retain_build_dependencies || retain_native_dependencies || retain_shared)
                && crate::builtins::has_staged_libraries()
                && crate::session::daemon_cache("FLUX_EXPERIMENT_LAZY_DEPENDENCY_PREFIX")
            {
                // A retained graph already has the decoded built-ins. The
                // staged suite guarantees their crate names and order.
                let known = semantic::embedded_hashes()?;
                let dependencies = semantic::DependencyInputs::resolve(
                    &paths,
                    &known,
                    libraries.dependency_files,
                    libraries.cache,
                    archive_read,
                )?;
                return load(None, dependencies, None);
            }
            let state = crate::flib::time("dependency state initialization", DependencyState::new)?;
            let dependencies = state.resolve(
                &paths,
                libraries.dependency_files,
                libraries.cache,
                archive_read,
            )?;
            return load(Some(state), dependencies, None);
        }

        // Discovery only needs identities, which are known before decoding
        // the compiler-owned prefix. The dependencies' rows then need only
        // the prefix's layout, so they decode beside its own rows.
        let known = semantic::embedded_hashes()?;
        let files = libraries.dependency_files;
        let cache = libraries.cache;
        let discover = || {
            crate::backend_workers::with_limit(workers - 1, || {
                semantic::DependencyInputs::resolve(&paths, &known, files, cache, archive_read)
            })
        };
        // An unchanged source may need only the dependencies' items.
        let decode_early = stale_source || !(kind == CrateType::Lib || checked_only);
        let strategy = crate::builtins::selected_strategy();
        let early_inputs = std::sync::OnceLock::new();
        std::thread::scope(|scope| {
            let (layouts, layout) = std::sync::mpsc::channel();
            let (inputs, resolved) = std::sync::mpsc::channel();
            let (batches, batch) = std::sync::mpsc::channel();
            // Without this thread the channels close, and the caller does the work.
            let _ = std::thread::Builder::new().spawn_scoped(scope, || {
                let (inputs, batches, layout) = (inputs, batches, layout);
                let _strategy = crate::builtins::strategy_scope(strategy);
                let found = discover();
                let early = (found.as_ref().ok())
                    .filter(|_| decode_early)
                    .map(|found| early_inputs.get_or_init(|| found.clone()));
                let _ = inputs.send(found);
                if let Some(early) = early
                    && let Ok(layout) = layout.recv()
                    && let Ok(Some(batch)) = crate::backend_workers::with_limit(workers - 1, || {
                        semantic::decode_early(scope, layout, early)
                    })
                {
                    let _ = batches.send(batch);
                }
            });
            let resolve = || resolved.recv().unwrap_or_else(|_| discover());
            let mut batch = Some(semantic::EarlyBatch(batch));
            let mut layouts = Some(layouts);
            let mut loaded = None;
            crate::builtins::activate_selected_while(crate::builtins::Overlap {
                layout: &mut |layout| {
                    if let Some(layouts) = layouts.take() {
                        let _ = layouts.send(layout);
                    }
                },
                interface: &mut |db, items, sigs, indices| {
                    loaded = Some(crate::backend_workers::with_limit(workers - 1, || {
                        let state = crate::flib::time("dependency state initialization", || {
                            DependencyState::from_interface(db, items, sigs, indices)
                        })?;
                        load(Some(state), resolve()?, batch.take())
                    }));
                },
            })?;
            drop(layouts);
            if let Some(loaded) = loaded {
                return loaded;
            }
            // Another compilation activated the suite in the meantime.
            let state = crate::flib::time("dependency state initialization", DependencyState::new)?;
            load(Some(state), resolve()?, None)
        })
    })
}

pub(super) struct PreparedSemantics {
    pub semantic_inputs: Option<(flux_ty::flib::LoadedTypes, DependencyMir)>,
    pub dependency_ordinals: Option<Arc<flux_codegen::DefinitionOrdinalPrefix>>,
    pub dependency_native_symbols: Option<Arc<std::sync::OnceLock<Arc<HashSet<String>>>>>,
}

pub(super) fn prepare_eager_semantics(
    state: &mut DependencyState,
    check_dependencies: Option<CheckDependencies>,
    deferred: bool,
    demand_inputs: Option<&semantic::DependencyInputs>,
    specialization_checksums: Option<&[u8]>,
    mode: &CompileMode,
    timings: &mut crate::build::Timings,
) -> Result<PreparedSemantics, String> {
    let defer_link_closures = mode.defer_link_closures;
    let mut dependency_ordinals = None;
    let mut dependency_native_symbols = None;
    let semantic_inputs = match check_dependencies {
        Some(CheckDependencies::CheckedForLink { imports, retain }) => {
            let loaded = timings.time("dependency type preparation", || prepare_types(state))?;
            let imported = imports
                .fork_for_link(std::mem::take(&mut state.required_instances))
                .map_err(|e| e.to_string())?;
            // A check followed by the first native link has already matched
            // all semantic sections and attached the object requirements.
            // Keep that graph under the exact native checksums. A subsequent
            // build still needs a matching specialization cache entry.
            let seed = demand_inputs.and_then(|dependencies| {
                if !retain {
                    return None;
                }
                check_dependencies::Key::for_native_daemon(
                    dependencies,
                    specialization_checksums?,
                    defer_link_closures,
                )
            });
            let imported = if let Some(key) = seed {
                let retained = check_dependencies::retain(
                    key,
                    check_dependencies::Retention::Normal,
                    state,
                    &loaded,
                    imported,
                );
                dependency_ordinals = retained.ordinals;
                dependency_native_symbols = retained.native_symbols;
                DependencyMir::Shared(retained.mir)
            } else {
                DependencyMir::Owned(Box::new(imported))
            };
            Some((loaded, imported))
        }
        Some(CheckDependencies::Cached(types, imports)) => {
            dependency_ordinals = imports.ordinals;
            dependency_native_symbols = imports.native_symbols;
            let loaded = timings.time("reuse dependency types", || types.fork_for_source());
            Some((loaded, DependencyMir::Shared(imports.mir)))
        }
        Some(CheckDependencies::Load(key, retention)) if !deferred => {
            let loaded = timings.time("dependency type preparation", || prepare_types(state))?;
            let imported = prepare_mir(state, None)?;
            let retained = check_dependencies::retain(key, retention, state, &loaded, imported);
            dependency_ordinals = retained.ordinals;
            dependency_native_symbols = retained.native_symbols;
            Some((loaded, DependencyMir::Shared(retained.mir)))
        }
        _ if !deferred => {
            let loaded = timings.time("dependency type preparation", || prepare_types(state))?;
            let imported = prepare_mir(state, Some(loaded.signatures()))?;
            // A whole program emits every static. Their deferred data is
            // read while the crate is checked and its instances collected.
            if mode.whole_program
                && crate::backend_workers::limit().get() > 1
                && let Some(read) = imported.static_data_reader()
            {
                let _ = std::thread::Builder::new().spawn(read);
            }
            Some((loaded, DependencyMir::Owned(Box::new(imported))))
        }
        _ => None,
    };
    Ok(PreparedSemantics {
        semantic_inputs,
        dependency_ordinals,
        dependency_native_symbols,
    })
}
