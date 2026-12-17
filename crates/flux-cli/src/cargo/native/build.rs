//! Dependency-ordered Fluxlib builds sharing immutable compiler-owned libraries.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use flux_hir::{ProcMacro, ProcMacroKind, ProcMacroResolver};
use flux_intern::Symbol;
use serde::{Deserialize, Serialize};

use crate::build::SourceInput;
use crate::flib::semantic::{CheckedArtifacts, FreshArtifacts};
use crate::flib_build::specialization_object::Specializations;
use crate::flib_build::{
    ArtifactOutput, ExecutableReuse, ExternalLibraries, PipelineMetadata, PipelinedLibrary,
    PrefetchedRelink, PublishMetadata,
};
use crate::{BuildOptions, CrateType};

mod addition;
pub(super) mod check_graph;
pub(super) mod preflight;
mod unused;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
struct Macro {
    name: String,
    kind: String,
    helpers: Option<Vec<String>>,
    descriptor: Vec<u8>,
}

impl Macro {
    fn exports(exports: &[ProcMacro]) -> Result<Vec<Self>, String> {
        exports
            .iter()
            .map(|export| {
                Ok(Macro {
                    name: export.name.to_string(),
                    kind: match export.kind {
                        ProcMacroKind::Function => "function",
                        ProcMacroKind::Attribute => "attribute",
                        ProcMacroKind::Derive => "derive",
                    }
                    .into(),
                    helpers: export
                        .helpers
                        .as_ref()
                        .map(|h| h.iter().map(ToString::to_string).collect()),
                    descriptor: export
                        .expander
                        .flib_descriptor()
                        .ok_or("procedural macro host has no persistent descriptor")?,
                })
            })
            .collect()
    }
}

/// Crates whose build script or macro host is still running when the target
/// graph starts. Every other crate is scheduled as usual; these become ready
/// when their host job is done.
pub(super) struct LateSources<'a> {
    /// The source indices that wait for a host job.
    pub(super) waiting: BTreeSet<usize>,
    /// One item for each host job as it finishes: the sources that it
    /// completes. The items end when no host job is left. A crate still
    /// waiting then has a failed host.
    pub(super) hosts: Box<dyn Iterator<Item = LateHost> + Send + 'a>,
    /// Job slots the host jobs still occupy. It only decreases, and every
    /// decrease is followed by an item of `hosts`.
    pub(super) host_jobs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// The sources that one host job completes, by index.
pub(super) type LateHost = Result<Vec<(usize, SourceInput)>, String>;

/// Reports a failed job during unwinding too, so the scheduler can stop
/// waiting before the thread scope propagates the worker's panic.
pub(super) struct JobCompletion<T> {
    pub(super) sender: std::sync::mpsc::Sender<(usize, Result<T, String>)>,
    pub(super) index: usize,
    pub(super) result: Option<Result<T, String>>,
}

impl<T> Drop for JobCompletion<T> {
    fn drop(&mut self) {
        let result = self
            .result
            .take()
            .unwrap_or_else(|| Err("compiler unit panicked".into()));
        let _ = self.sender.send((self.index, result));
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
struct Request {
    file: PathBuf,
    name: String,
    edition: String,
    directory: Option<PathBuf>,
    package: Option<(PathBuf, String, Option<String>)>,
    cfg: Vec<String>,
    environment: Option<BTreeMap<String, String>>,
    #[serde(default)]
    immutable_source: bool,
    macros: Option<Vec<Macro>>,
    externs: Vec<(String, PathBuf)>,
    output: PathBuf,
    library: bool,
    metadata_only: bool,
    /// Type and borrow checking only, for `flux check`.
    #[serde(default)]
    check: bool,
    backend_jobs: usize,
    optimize: bool,
    fast_build: bool,
    #[serde(default)]
    optimize_build_script: bool,
    debug_assertions: bool,
    panic_strategy: String,
    timings: bool,
    #[serde(default)]
    codegen_units: Option<std::num::NonZeroUsize>,
    #[serde(default)]
    lto: bool,
    #[serde(default)]
    strip: Option<bool>,
    #[serde(default)]
    jit: bool,
    native: crate::native_link::Request,
}

impl Request {
    fn replay_warnings(&self) {
        if !self.immutable_source {
            crate::flib_build::replay_warnings(&self.output);
        }
    }

    fn append_fresh_status(&self, status: &mut String) {
        writeln!(status, "Fresh {}", self.name).expect("writing to a string");
        if !self.immutable_source
            && let Some(warnings) = crate::flib_build::warnings_for_replay(&self.output)
        {
            eprint!("{status}{warnings}");
            status.clear();
        }
    }

    fn library_output(
        &self,
        directory: &Path,
        shared: Option<(&Path, bool)>,
    ) -> Result<PathBuf, String> {
        // Identity excludes plan position, compiler version, timing output and dependency contents.
        // Configuration and compiler changes are checked by the artifact's input snapshot.
        // Tests unwind and builds abort, and feature/profile modes keep separate artifacts.
        let identity = serde_json::to_vec(&(
            &self.file,
            &self.name,
            &self.edition,
            &self.package,
            &self.cfg,
            self.metadata_only,
            &self.panic_strategy,
            self.debug_assertions,
            self.optimize,
            self.fast_build,
        ))
        .map_err(|e| e.to_string())?;
        // Whole-program builds also use metadata-only libraries, but they
        // compile closures that a check leaves out of the published hash.
        let identity = if self.check {
            serde_json::to_vec(&("check", identity)).map_err(|e| e.to_string())?
        } else {
            identity
        };
        // Script subgraphs may build concurrently into the same directory.
        // Include generated source and dependency paths in their identities.
        let identity = if let Some((output, root)) = shared {
            let generated_dir = self.environment.as_ref().and_then(|env| env.get("OUT_DIR"));
            serde_json::to_vec(&(
                identity,
                generated_dir,
                &self.externs,
                root.then_some(output),
            ))
            .map_err(|e| e.to_string())?
        } else {
            identity
        };
        let hash = blake3::hash(&identity).to_hex();
        Ok(directory.join(format!("{}-{}.flib", self.name, &hash[..16])))
    }

    fn new(source: &SourceInput, options: BuildOptions) -> Result<Self, String> {
        let mut cfg: Vec<_> = source.cfg.names.iter().map(ToString::to_string).collect();
        cfg.extend(source.cfg.values.iter().map(|(k, v)| format!("{k}={v:?}")));
        let macros = source
            .host_macros
            .as_deref()
            .map(Macro::exports)
            .transpose()?;
        Ok(Self {
            file: source.file.clone(),
            name: source.name.clone(),
            edition: match source.edition {
                flux_syntax::Edition::E2015 => "2015",
                flux_syntax::Edition::E2018 => "2018",
                flux_syntax::Edition::E2021 => "2021",
                flux_syntax::Edition::E2024 => "2024",
            }
            .into(),
            directory: source.compilation_dir.clone(),
            package: source.package_identity.clone(),
            cfg,
            environment: source.environment.clone(),
            immutable_source: source.immutable_source,
            macros,
            externs: Vec::new(),
            output: PathBuf::new(),
            library: true,
            metadata_only: false,
            check: false,
            backend_jobs: 1,
            optimize: options.optimize,
            fast_build: options.fast_build,
            optimize_build_script: options.optimize_build_script,
            debug_assertions: options.debug_assertions(),
            panic_strategy: options.panic_strategy.as_str().into(),
            timings: options.timings,
            codegen_units: options.codegen_units,
            lto: options.lto,
            strip: options.strip,
            jit: options.jit,
            native: Default::default(),
        })
    }

    fn source(&self) -> Result<SourceInput, String> {
        let resolver = crate::proc_macro::FlibHostResolver::default();
        let macros = self
            .macros
            .as_ref()
            .map(|exports| {
                exports
                    .iter()
                    .map(|export| {
                        Ok(ProcMacro {
                            name: Symbol::intern(&export.name),
                            kind: match export.kind.as_str() {
                                "function" => ProcMacroKind::Function,
                                "attribute" => ProcMacroKind::Attribute,
                                "derive" => ProcMacroKind::Derive,
                                _ => {
                                    return Err(
                                        "invalid procedural macro kind in build unit".into()
                                    );
                                }
                            },
                            helpers: export
                                .helpers
                                .as_ref()
                                .map(|h| h.iter().map(|s| Symbol::intern(s)).collect()),
                            expander: resolver.resolve(&export.descriptor)?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            })
            .transpose()?;
        Ok(SourceInput {
            file: self.file.clone(),
            name: self.name.clone(),
            edition: crate::cargo::edition(&self.edition)?,
            compilation_dir: self.directory.clone(),
            package_identity: self.package.clone(),
            cfg: crate::cargo::cfg(&self.cfg, &[])?,
            environment: self.environment.clone(),
            host_macros: macros,
            dependencies: Vec::new(),
            immutable_source: self.immutable_source,
        })
    }
}

/// Private version-coupled worker protocol, invoked only by the native build driver.
pub(crate) fn worker(path: &Path) -> Result<bool, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let request: Request = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    compile_request(
        &request,
        &Default::default(),
        None,
        request.backend_jobs,
        ExecutableCaches::default(),
    )
}

#[derive(Default)]
struct ExecutableCaches<'a> {
    specializations: Option<Specializations>,
    relink: Option<PrefetchedRelink>,
    checked_artifact: Option<crate::flib_build::CheckedArtifact<'a>>,
}

fn compile_request(
    request: &Request,
    artifacts: &FreshArtifacts,
    dependency_files: Option<&[&Path]>,
    workers: usize,
    caches: ExecutableCaches<'_>,
) -> Result<bool, String> {
    compile_request_pipelined(
        request,
        artifacts,
        dependency_files,
        &request.externs,
        None,
        workers,
        caches,
    )
}

/// Executables of one build compile beside each other while the library files
/// that they read stay below this size together. With five at once, programs
/// with 20 to 51 MB of libraries took 11 to 23 times that size each.
const PROGRAMS_INPUT: u64 = 256 * 1024 * 1024;

/// The size of the libraries of the executables that compile at the moment.
struct Programs {
    input: std::sync::Mutex<u64>,
    finished: std::sync::Condvar,
}

impl Programs {
    /// Waits until a program with `input` bytes of libraries may compile. One
    /// always may, whatever its size.
    fn enter(&self, input: u64) -> impl Drop + '_ {
        struct Leave<'a>(&'a Programs, u64);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                *self.0.lock() -= self.1;
                self.0.finished.notify_all();
            }
        }
        let mut compiling = self
            .finished
            .wait_while(self.lock(), |compiling| {
                *compiling > 0 && *compiling + input > PROGRAMS_INPUT
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *compiling += input;
        drop(compiling);
        Leave(self, input)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, u64> {
        (self.input.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

static PROGRAMS: Programs = Programs {
    input: std::sync::Mutex::new(0),
    finished: std::sync::Condvar::new(),
};

fn compile_request_pipelined(
    request: &Request,
    artifacts: &FreshArtifacts,
    dependency_files: Option<&[&Path]>,
    externs: &[(String, PathBuf)],
    pipeline: Option<PipelinedLibrary<'_>>,
    workers: usize,
    caches: ExecutableCaches<'_>,
) -> Result<bool, String> {
    let kind = if request.library {
        CrateType::Lib
    } else {
        CrateType::Bin
    };
    let options = BuildOptions {
        panic_strategy: crate::cargo::parse_panic_strategy(&request.panic_strategy)?,
        optimize: request.optimize,
        fast_build: request.fast_build,
        optimize_build_script: request.optimize_build_script,
        debug_assertions: Some(request.debug_assertions),
        timings: request.timings,
        codegen_units: request.codegen_units,
        lto: request.lto,
        strip: request.strip,
        jit: request.jit,
    };
    options.validate()?;
    crate::builtins::select_for_strategy(options.panic_strategy)?;
    let _strategy = crate::builtins::strategy_scope(options.panic_strategy)?;
    let source = request.source()?;
    let native = request.native.link();
    let libraries = ExternalLibraries {
        externs,
        dependency_files,
        cache: Some(artifacts),
    };
    let stale = request.library
        && !request.metadata_only
        && pipeline.is_some()
        && !options.optimized()
        && (pipeline
            .as_ref()
            .is_some_and(|stage| stage.projected_root.is_some())
            || crate::flib_build::built_library_source_changed(&source, &request.output));
    let reused = if stale {
        if options.timings {
            eprintln!("source changed since the last build of {}", request.name);
        }
        None
    } else if request.library || request.metadata_only {
        crate::backend_workers::with_limit(workers, || {
            crate::flib_build::is_fresh_with_capability(
                &source,
                &request.output,
                options,
                libraries,
                kind,
                request.metadata_only,
                artifacts,
            )
        })?
        .then_some(ExecutableReuse::Fresh)
    } else {
        crate::backend_workers::with_limit(workers, || {
            crate::flib_build::reuse_executable(
                &source,
                &request.output,
                options,
                libraries,
                &native,
                artifacts,
                caches.relink,
            )
        })?
    };
    if let Some(reused) = reused {
        let status = match reused {
            ExecutableReuse::Fresh => "Fresh",
            ExecutableReuse::Relinked => "Relinked",
        };
        eprintln!("{status} {}", request.name);
        request.replay_warnings();
        return Ok(true);
    }
    let _program = (kind == CrateType::Bin && !request.check).then(|| {
        flux_codegen::expect_program();
        let size = |file: &&Path| std::fs::metadata(file).map_or(0, |file| file.len());
        PROGRAMS.enter(dependency_files.unwrap_or_default().iter().map(size).sum())
    });
    if request.check {
        eprintln!("Checking {}", request.name);
    } else {
        eprintln!("Compiling {}", request.name);
    }
    crate::backend_workers::with_limit(workers, || {
        crate::flib_build::compile_native_pipelined(
            &source,
            ArtifactOutput {
                path: &request.output,
                pipeline,
                specializations: caches.specializations,
                check: request.check,
                stale_source: stale,
                unpublished_snapshot: None,
                checked_artifact: caches.checked_artifact,
            },
            options,
            kind,
            request.metadata_only,
            libraries,
            &native,
        )
    })
}

pub(super) struct EarlyLibrary(Request);

impl EarlyLibrary {
    pub(super) fn new(
        source: &SourceInput,
        options: BuildOptions,
        directory: &Path,
    ) -> Result<Self, String> {
        let mut request = Request::new(source, options)?;
        request.output = request.library_output(directory, None)?;
        Ok(Self(request))
    }

    pub(super) fn destination(&self) -> &Path {
        &self.0.output
    }

    pub(super) fn compile(&self, stage: &Path, artifacts: &FreshArtifacts) -> Result<bool, String> {
        compile_request_pipelined(
            &self.0,
            artifacts,
            Some(&[]),
            &[],
            Some(PipelinedLibrary {
                directory: stage
                    .parent()
                    .expect("early output has a staging directory"),
                output: stage,
                publish: None,
                sync_cache: false,
                transient: false,
                projected_root: None,
            }),
            1,
            ExecutableCaches::default(),
        )
    }
}

pub(crate) fn run(
    sources: &[SourceInput],
    root: usize,
    output: &Path,
    options: BuildOptions,
    jobs: usize,
    library: bool,
    native: &flux_codegen::NativeLink,
) -> Result<ExitCode, String> {
    run_with_early_libraries(
        sources,
        root,
        output,
        options,
        jobs,
        library,
        native,
        &BTreeMap::new(),
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_with_early_libraries(
    sources: &[SourceInput],
    root: usize,
    output: &Path,
    options: BuildOptions,
    jobs: usize,
    library: bool,
    native: &flux_codegen::NativeLink,
    early_libraries: &BTreeMap<PathBuf, PathBuf>,
    graph: Option<preflight::Probe<'_>>,
    late: Option<LateSources<'_>>,
    beside: Option<&Beside<'_>>,
) -> Result<ExitCode, String> {
    let parent = output.parent().ok_or("build output has no parent")?;
    let artifacts = FreshArtifacts::for_package_outputs(parent, output);
    run_in_directory(
        sources,
        root,
        Destination {
            output,
            dependencies: &parent.join("deps"),
            artifacts: &artifacts,
            shared_outputs: false,
            optimize_root: false,
            early_libraries,
            late,
            beside,
            mode: Mode::Build(graph),
        },
        options,
        jobs,
        library,
        native,
    )
}

pub(super) fn checked_output(output: &Path, strategy: &str) -> Option<PathBuf> {
    let name = output.file_name()?.to_str()?;
    Some(output.with_file_name(format!("check-{strategy}-{name}")))
}

/// Type- and borrow-checks the root and its dependencies without generating
/// code. Libraries are metadata-only artifacts beside those of builds, and a
/// checked executable records its result at `output`.
pub(super) fn check(
    sources: &[SourceInput],
    root: usize,
    output: &Path,
    options: BuildOptions,
    jobs: usize,
    target: CheckTarget<'_>,
    native: &flux_codegen::NativeLink,
) -> Result<ExitCode, String> {
    let parent = output.parent().ok_or("check output has no parent")?;
    let artifacts = FreshArtifacts::for_package_outputs(parent, output);
    run_in_directory(
        sources,
        root,
        Destination {
            output,
            dependencies: &parent.join("deps"),
            artifacts: &artifacts,
            shared_outputs: false,
            optimize_root: false,
            early_libraries: &BTreeMap::new(),
            late: None,
            beside: None,
            mode: Mode::Check(target.graph),
        },
        options,
        jobs,
        target.library,
        native,
    )
}

/// All callers preparing scripts for the same plan use the same dependency directory.
pub(super) fn run_script(
    sources: &[SourceInput],
    output: &Path,
    directory: &Path,
    artifacts: &FreshArtifacts,
    options: BuildOptions,
    jobs: usize,
    native: &flux_codegen::NativeLink,
) -> Result<ExitCode, String> {
    let root = sources.len().checked_sub(1).ok_or("missing build script")?;
    run_in_directory(
        sources,
        root,
        Destination {
            output,
            dependencies: directory,
            artifacts,
            shared_outputs: true,
            optimize_root: options.optimize_build_script,
            early_libraries: &BTreeMap::new(),
            late: None,
            beside: None,
            mode: Mode::Build(None),
        },
        BuildOptions {
            optimize_build_script: false,
            ..options
        },
        jobs,
        false,
        native,
    )
}

pub(super) struct CheckTarget<'scope> {
    pub(super) library: bool,
    pub(super) graph: Option<check_graph::Probe<'scope>>,
}

pub(super) enum Mode<'scope> {
    Build(Option<preflight::Probe<'scope>>),
    Check(Option<check_graph::Probe<'scope>>),
}

/// How an executable makes room for others that need no library besides its
/// own.
pub(super) struct Beside<'a> {
    /// Called when its libraries are built, so that the others can start.
    pub(super) libraries_built: &'a (dyn Fn() + Sync),
    /// Its job slots from then on.
    pub(super) jobs: usize,
}

struct Destination<'a, 'scope> {
    output: &'a Path,
    dependencies: &'a Path,
    artifacts: &'a FreshArtifacts,
    shared_outputs: bool,
    optimize_root: bool,
    early_libraries: &'a BTreeMap<PathBuf, PathBuf>,
    late: Option<LateSources<'a>>,
    beside: Option<&'a Beside<'a>>,
    mode: Mode<'scope>,
}

fn run_in_directory(
    sources: &[SourceInput],
    root: usize,
    Destination {
        output,
        dependencies: directory,
        artifacts,
        shared_outputs,
        optimize_root,
        early_libraries,
        late,
        beside,
        mode,
    }: Destination<'_, '_>,
    options: BuildOptions,
    jobs: usize,
    library: bool,
    native: &flux_codegen::NativeLink,
) -> Result<ExitCode, String> {
    let (check, check_probe, build_probe) = match mode {
        Mode::Check(probe) => (true, probe, None),
        Mode::Build(probe) => (false, None, probe),
    };
    // The reuse paths below read every request before the graph starts.
    // With hosts still compiling, only the dependency scheduler runs.
    let hosts_ready = late.is_none();
    let (waiting, late_hosts, host_jobs) = match late {
        Some(late) => (late.waiting, Some(late.hosts), Some(late.host_jobs)),
        None => (BTreeSet::new(), None, None),
    };
    if !hosts_ready && check {
        return Err("a check cannot start before its hosts".into());
    }
    let sync_cache = !library
        && !check
        && !shared_outputs
        && !options.optimized()
        && crate::flib::use_standard_build_cache_sync()
        && output.is_file();
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let needed = needed_units(sources, root)?;
    let mut requests: BTreeMap<usize, Request> = BTreeMap::new();
    for &index in &needed {
        let mut request = Request::new(&sources[index], options)?;
        if index == root && !library {
            request.native = native.into();
            request.optimize_build_script |= optimize_root;
            // Every needed dependency is finished before the binary starts.
            request.backend_jobs = jobs;
        }
        // Native-linked executables keep one whole-program backend pass. The
        // DAG caches checked MIR instead of multiplying generic native objects.
        request.metadata_only = check
            || ((index != root) && !library && crate::flib_build::whole_program(native, options));
        request.check = check;
        request.externs = sources[index]
            .dependencies
            .iter()
            .map(|(name, id)| (name.clone(), requests[id].output.clone()))
            .collect();
        request.output = if index == root && !library {
            output.to_owned()
        } else {
            request.library_output(directory, shared_outputs.then_some((output, index == root)))?
        };
        request.library = index != root || library;
        requests.insert(index, request);
    }
    let built = if check && cfg!(unix) {
        take_built_libraries(
            &mut requests,
            sources,
            output.parent().expect("a package output directory"),
            directory,
            options,
            !library && crate::flib_build::whole_program(native, options),
            jobs,
        )?
    } else {
        BTreeSet::new()
    };
    if check
        && !requests[&root].output.is_file()
        && crate::daemon::serving()
        && std::env::var_os("FLUX_EXPERIMENT_COLD_CHECK_RETENTION").is_some()
    {
        // Retain intermediate imports only where another check can use them.
        // Each cache hit still requires the exact ordered artifact checksums.
        let mut groups = BTreeMap::<Vec<usize>, Vec<PathBuf>>::new();
        for (&index, request) in requests.iter().filter(|&(&index, _)| index != root) {
            let dependencies = sources[index]
                .dependencies
                .iter()
                .map(|(_, id)| *id)
                .collect();
            groups
                .entry(dependencies)
                .or_default()
                .push(request.output.clone());
        }
        artifacts.limit_cold_check_retention(
            requests[&root].output.clone(),
            groups
                .into_values()
                .filter(|group| group.len() > 1)
                .flatten()
                .collect(),
        );
    }
    let checked_requests: BTreeMap<_, Request> = if !check
        && hosts_ready
        && !shared_outputs
        && !options.optimized()
        && !options.fast_build
        && crate::daemon::serving()
        && std::env::var_os("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES").is_some()
    {
        let mut checked: BTreeMap<_, Request> = BTreeMap::new();
        for (&index, request) in &requests {
            let mut request = request.clone();
            request.metadata_only = true;
            request.check = true;
            request.externs = sources[index]
                .dependencies
                .iter()
                .map(|(alias, id)| (alias.clone(), checked[id].output.clone()))
                .collect();
            request.output = if request.library {
                request.library_output(directory, None)?
            } else if let Some(path) = checked_output(&request.output, &request.panic_strategy) {
                path
            } else {
                continue;
            };
            checked.insert(index, request);
        }
        checked
    } else {
        BTreeMap::new()
    };
    let checked_fingerprints = crate::flib::semantic::CheckedFingerprints::default();
    let checked_artifact = |index| {
        let request = checked_requests.get(&index)?;
        let files = needed_units(sources, index)
            .ok()?
            .into_iter()
            .filter(|&id| id != index)
            .map(|id| checked_requests[&id].output.as_path())
            .collect();
        Some(crate::flib_build::CheckedArtifact {
            path: &request.output,
            externs: &request.externs,
            files,
            fingerprints: &checked_fingerprints,
        })
    };
    // A library can publish a complete companion when its dependency closure
    // covers every input to the executable. Other graphs use the existing
    // executable-owned cache.
    let mut specialization_producer = None;
    if !library
        && !check
        && !shared_outputs
        && !optimize_root
        && !crate::flib_build::whole_program(native, options)
        && crate::flib_build::supports_dependency_specializations(options)
    {
        for (position, (_, index)) in sources[root].dependencies.iter().enumerate() {
            if sources[*index].host_macros.is_none()
                && needed_units(sources, *index)?.len() + 1 == needed.len()
            {
                specialization_producer = Some(*index);
                let externs = &mut requests
                    .get_mut(&root)
                    .expect("requested executable")
                    .externs;
                // Resolving this library first gives both jobs the same artifact
                // loading order and type identities.
                let producer = externs.remove(position);
                externs.insert(0, producer);
                break;
            }
        }
    }
    // A crate whose host is still running gets its request when it starts: a
    // build script chooses `cfg`s, and they name the crate's output. A direct
    // dependent then names that output too.
    let late_requests: BTreeMap<usize, std::sync::OnceLock<Request>> = (requests.keys())
        .filter(|&&index| {
            waiting.contains(&index)
                || (sources[index].dependencies.iter()).any(|(_, id)| waiting.contains(id))
        })
        .map(|&index| (index, std::sync::OnceLock::new()))
        .collect();
    let request_of = |index: usize| {
        (late_requests.get(&index).and_then(|late| late.get())).unwrap_or(&requests[&index])
    };
    let dependency_files = |index| -> Result<Vec<&Path>, String> {
        Ok(needed_units(sources, index)?
            .into_iter()
            .filter(|&dependency| dependency != index)
            .map(|dependency| request_of(dependency).output.as_path())
            .collect())
    };
    if !check
        && !library
        && !shared_outputs
        && !optimize_root
        && hosts_ready
        && std::env::var_os("FLUX_EXPERIMENT_ADDITION_RELINK").is_some()
        && !options.optimized()
        && let Some(result) = addition::build(
            sources,
            root,
            output,
            directory,
            &requests,
            options,
            native,
            jobs,
            &dependency_files,
        )?
    {
        return Ok(result);
    }
    if check
        && let Some(retained) = crate::flib_build::delta_output()
        && let Some((&edited, request)) = requests
            .iter()
            .find(|(_, request)| request.output == retained)
    {
        let started = options.timings.then(std::time::Instant::now);
        let validation =
            FreshArtifacts::for_check_validation(output.parent().expect("an output directory"));
        let kind = |index| {
            if requests[&index].library {
                CrateType::Lib
            } else {
                CrateType::Bin
            }
        };
        let remaining: Vec<_> = requests
            .keys()
            .copied()
            .filter(|&index| index != edited)
            .collect();
        // A dirty graph falls back to the dependency scheduler. On a fresh
        // graph these jobs only read, so they need no dependency ordering.
        let workers = jobs.min(remaining.len() / 8).max(1);
        let graph = check_graph::enabled();
        let probe = check_probe
            .filter(|probe| graph.is_some_and(|payload| probe.matches(payload, edited, &requests)));
        if probe.is_none()
            && workers > 1
            && let Some(payload) = graph
            && !check_graph::retains(payload, edited, &requests)
        {
            let paths: BTreeSet<_> = requests
                .values()
                .map(|request| request.output.as_path())
                .collect();
            let paths: Vec<_> = paths.into_iter().collect();
            crate::flib::time("check graph freshness records", || {
                validation.prefetch_freshness(&paths, workers);
            });
        }
        let record_graph = |payload| {
            if let Some(checked) = validation.checked_artifacts(
                requests.values().map(|request| request.output.as_path()),
                remaining
                    .iter()
                    .map(|index| requests[index].output.as_path()),
            ) {
                check_graph::record(payload, edited, &requests, checked, workers);
            }
        };
        let files = dependency_files(edited)?;
        let fresh = |index| {
            let request = &requests[&index];
            dependency_files(index).is_ok_and(|files| {
                crate::flib_build::is_fresh_with_capability(
                    &sources[index],
                    &request.output,
                    options,
                    ExternalLibraries {
                        externs: &request.externs,
                        dependency_files: Some(&files),
                        cache: Some(&validation),
                    },
                    kind(index),
                    request.metadata_only,
                    &validation,
                )
                .unwrap_or(false)
            })
        };
        let check_edit = |pending_proof: Option<&CheckedArtifacts>| {
            let body = crate::flib_build::check_body_delta(
                &sources[edited],
                &request.output,
                options,
                ExternalLibraries {
                    externs: &request.externs,
                    dependency_files: Some(&files),
                    cache: Some(&validation),
                },
                kind(edited),
                &validation,
                pending_proof,
            );
            let valid = match body {
                Some(
                    crate::flib_build::CheckEdit::Body(_)
                    | crate::flib_build::CheckEdit::FreshSuffix,
                ) => true,
                Some(crate::flib_build::CheckEdit::Addition(..)) => false,
                None => fresh(edited),
            };
            (body, valid)
        };
        let reuse_graph =
            |payload, workers| check_graph::reuse(payload, edited, &requests, workers);
        let mut checked_graph = None;
        let (body, edited_valid, reused_graph) = if let Some(probe) = probe {
            let proposed = check_edit(Some(probe.artifacts()));
            checked_graph = probe.checked();
            let current = checked_graph.is_some();
            // If the graph changed, the edit must independently verify the
            // dependency revisions before it can use the per-crate fallback.
            let (body, valid) = if current { proposed } else { check_edit(None) };
            if options.timings && valid && current {
                eprintln!("used prefetched check graph proof");
            }
            (body, valid, valid && current)
        } else if let Some(payload) = graph
            && workers > 1
        {
            // The retained proof covers the other crates. It can read their
            // inputs while this thread checks the edited crate.
            std::thread::scope(|scope| {
                let graph = scope.spawn(|| reuse_graph(payload, workers - 1));
                let (body, valid) = check_edit(None);
                let graph = graph
                    .join()
                    .expect("check graph validation worker panicked");
                (body, valid, valid && graph)
            })
        } else {
            let (body, valid) = check_edit(None);
            (
                body,
                valid,
                valid && graph.is_some_and(|payload| reuse_graph(payload, workers)),
            )
        };
        if edited_valid
            && (reused_graph
                || (std::thread::scope(|scope| {
                    let mut chunks = remaining.chunks(remaining.len().div_ceil(workers).max(1));
                    let first = chunks.next().unwrap_or_default();
                    let workers: Vec<_> = chunks
                        .map(|chunk| scope.spawn(move || chunk.iter().copied().all(fresh)))
                        .collect();
                    let mut valid = first.iter().copied().all(fresh);
                    for worker in workers {
                        valid &= worker.join().expect("check validation worker panicked");
                    }
                    valid
                }) && validation.validation_is_current()))
        {
            if let Some(payload) = graph
                && !reused_graph
            {
                record_graph(payload);
            }
            if let Some(started) = started {
                if reused_graph {
                    eprintln!("reused check graph validation");
                }
                let phase = if body.is_some() {
                    "isolated check and graph validation"
                } else {
                    "fresh check graph validation"
                };
                eprintln!("{phase}: {:.2?}", started.elapsed());
            }
            let mut status = String::new();
            for (&index, request) in &requests {
                if index == edited
                    && let Some(crate::flib_build::CheckEdit::Body(function)) = &body
                {
                    writeln!(status, "Checked {} ({function} body only)", request.name)
                        .expect("writing to a string");
                } else {
                    request.append_fresh_status(&mut status);
                }
            }
            eprint!("{status}");
            return Ok(ExitCode::SUCCESS);
        }
        let executable_addition = edited == root
            && !library
            && !options.optimized()
            && std::env::var_os("FLUX_EXPERIMENT_ADDITION_RELINK").is_some();
        if (request.library || executable_addition)
            && let Some(crate::flib_build::CheckEdit::Addition(added, declaration)) = body
            && let Some(payload) = graph
            && let Some(graph) = {
                if executable_addition
                    && declaration.is_some()
                    && !check_graph::retains(payload, edited, &requests)
                    && remaining.iter().copied().all(fresh)
                    && validation.validation_is_current()
                {
                    record_graph(payload);
                }
                check_graph::proves_unused(payload, edited, &requests, &added.name, workers)
            }
        {
            let mut timings = crate::build::Timings::new(options.timings, "addition proof elapsed");
            let mut added = *added;
            let mut snapshot = declaration.as_deref().and_then(|declaration| {
                crate::flib_build::check_addition_delta(
                    &request.output,
                    options,
                    &added,
                    declaration,
                )
            });
            let isolated = snapshot.is_some();
            if !isolated {
                added.prefix = None;
            }
            if !isolated && request.library && graph.current(workers) {
                eprintln!("Checking {}", request.name);
                if !crate::backend_workers::with_limit(jobs, || {
                    crate::flib_build::compile_native_pipelined(
                        &sources[edited],
                        ArtifactOutput {
                            path: &request.output,
                            pipeline: None,
                            specializations: None,
                            check: true,
                            stale_source: true,
                            unpublished_snapshot: Some(&mut snapshot),
                            checked_artifact: None,
                        },
                        options,
                        CrateType::Lib,
                        true,
                        ExternalLibraries {
                            externs: &request.externs,
                            dependency_files: Some(&files),
                            cache: Some(artifacts),
                        },
                        &request.native.link(),
                    )
                })? {
                    return Ok(ExitCode::FAILURE);
                }
            }
            if let Some(snapshot) = snapshot
                && timings.time("addition source freshness", || {
                    if isolated {
                        snapshot.observed_inputs_current()
                    } else {
                        snapshot.matches_edit(added.baseline.clone(), &added.path, added.digest)
                    }
                })
                && timings.time("addition graph freshness", || {
                    (isolated
                        && checked_graph
                            .as_ref()
                            .is_some_and(|checked| std::sync::Arc::ptr_eq(checked, &graph)))
                        || graph.current(workers)
                })
            {
                eprintln!("Checked {} (added function {})", request.name, added.name);
                if options.timings && isolated {
                    eprintln!("checked added function in isolation");
                }
                if !library
                    && std::env::var_os("FLUX_EXPERIMENT_ADDITION_RELINK").is_some()
                    && let Some(executable_sources) = validation
                        .read(&requests[&root].output)
                        .ok()
                        .and_then(|artifact| artifact.snapshot().cloned())
                {
                    if executable_addition {
                        crate::flib_build::remember_executable_addition(&request.output, &added);
                    }
                    graph.record_addition(check_graph::AdditionProof {
                        added,
                        producer_sources: snapshot,
                        executable_sources,
                    });
                }
                let mut status = String::new();
                for index in remaining {
                    requests[&index].append_fresh_status(&mut status);
                }
                eprint!("{status}");
                return Ok(ExitCode::SUCCESS);
            }
        }
    }
    enum Phase {
        Metadata(PathBuf),
        Finished(bool),
        /// A host job finished. The crates that waited for it can start.
        Host(Vec<(usize, SourceInput)>),
        HostsFinished,
    }
    // An executable's dependencies can start from each other's metadata. The
    // executable itself links their objects, so it waits for them to finish.
    let pipeline = !check
        && (library || !crate::flib_build::whole_program(native, options))
        && jobs > 1
        && !shared_outputs
        && needed.len() > 1;
    let mut early = BTreeMap::<usize, PathBuf>::new();
    let mut staged = BTreeMap::new();
    for (&index, request) in &requests {
        if let Some(path) = early_libraries.get(&request.output)
            && crate::flib_build::is_fresh_with_capability(
                &sources[index],
                path,
                options,
                ExternalLibraries {
                    externs: &[],
                    dependency_files: Some(&[]),
                    cache: Some(artifacts),
                },
                CrateType::Lib,
                false,
                artifacts,
            )?
        {
            staged.insert(index, path.clone());
        }
    }
    let prepare_specializations = |producer: usize, workers| {
        let root_request = request_of(root);
        let library = &request_of(producer).output;
        if crate::flib_build::specialization_object::defer_to_executable(
            library,
            &root_request.output,
        ) {
            return None;
        }
        let files = dependency_files(root).ok()?;
        let source = root_request.source().ok()?;
        if crate::flib_build::ensure_binary_fresh(
            &source,
            &root_request.output,
            options,
            ExternalLibraries {
                externs: &root_request.externs,
                dependency_files: Some(&files),
                cache: Some(artifacts),
            },
            native,
            artifacts,
        )
        .ok()?
        {
            return None;
        }
        crate::backend_workers::with_limit(workers, || {
            crate::flib_build::prepare_library_specializations(
                library,
                &files,
                artifacts,
                options,
                Some(&root_request.output),
            )
        })
    };
    let mut done: BTreeSet<_> = staged
        .keys()
        .copied()
        .chain(built.iter().copied())
        .collect();
    if cfg!(unix)
        && jobs > 1
        && !shared_outputs
        && early_libraries.is_empty()
        && hosts_ready
        && output.is_file()
    {
        let started = options.timings.then(std::time::Instant::now);
        load_dependencies_ahead(&requests, sources, |index| &request_of(index).output)?;
        done = preflight::libraries(
            &requests,
            sources,
            output.parent().expect("a package output directory"),
            options,
            jobs,
            &dependency_files,
            &built,
            build_probe,
        );
        if let Some(started) = started {
            eprintln!(
                "library freshness preflight: {} fresh in {:.2?}",
                done.len(),
                started.elapsed()
            );
        }
        print_fresh(&requests, &done);
        // Preflight only marks a library fresh after all its dependencies.
        // With just one library left, the binary is its only consumer.
        if !library
            && !optimize_root
            && !options.optimized()
            && done.len() + 2 == requests.len()
            && crate::flib_build::unused_exports::enabled()
            && let Some((&index, producer)) = requests
                .iter()
                .find(|(i, req)| req.library && !done.contains(i))
            && !requests.values().any(|other| {
                other.library
                    && other
                        .externs
                        .iter()
                        .any(|(_, path)| path == &producer.output)
            })
            && let Some(result) = unused::try_reuse(
                (producer, &dependency_files(index)?),
                (&requests[&root], &dependency_files(root)?),
                directory,
                options,
                jobs,
            )?
        {
            return Ok(result);
        }
        // With all libraries already published, only the executable can
        // need work. Its normal path still validates or relinks the output.
        if !check
            && !library
            && pipeline
            && specialization_producer.is_none()
            && done.len() + 1 == requests.len()
        {
            let dependencies = dependency_files(root)?;
            if compile_request(
                &requests[&root],
                artifacts,
                Some(&dependencies),
                jobs,
                ExecutableCaches {
                    checked_artifact: checked_artifact(root),
                    ..ExecutableCaches::default()
                },
            )? {
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!("compilation of {} failed", sources[root].name);
            return Ok(ExitCode::FAILURE);
        }
    } else {
        print_fresh(&requests, &built);
    }
    // An unoptimized whole program reads its dependencies as its package
    // library does, in this process, so it starts from that library's graph.
    let program_prefix = !check
        && !library
        && !optimize_root
        && !options.optimized()
        && crate::flib_build::whole_program(native, options);
    let share_prefix = if check {
        output.is_file() && std::env::var_os("FLUX_EXPERIMENT_REUSE_CHECK_PREFIX").is_some()
    } else {
        !shared_outputs
            && !optimize_root
            && hosts_ready
            && !crate::flib_build::whole_program(native, options)
            && std::env::var_os("FLUX_EXPERIMENT_REUSE_NATIVE_PREFIX").is_some()
            // On the first build after a check the binary can import the
            // checked graph directly. Avoid pinning a second copy through
            // the first link. If promotion misses, load the inputs normally.
            && (output.is_file()
                || checked_requests
                    .get(&root)
                    .is_none_or(|request| !request.output.is_file()))
    };
    if !library
        && (program_prefix || (share_prefix && crate::daemon::serving()))
        && let Some(((_, producer), direct)) = sources[root].dependencies.split_last()
        && sources[*producer].dependencies == direct
        && !done.contains(producer)
    {
        // A binary normally inherits the package library's dependencies,
        // then adds that library as its final input.
        artifacts.plan_import_prefix(&requests[producer].output, output);
    } else if !library
        && !check
        && !shared_outputs
        && !optimize_root
        && !options.optimized()
        && !crate::flib_build::whole_program(native, options)
    {
        // An edited library loads the packages that did not change. The
        // executable needs them as well, so it starts from that graph if
        // they come first in its own.
        let mut largest = None;
        for &index in requests.keys() {
            let dependencies = &sources[index].dependencies;
            if index != root
                && !done.contains(&index)
                && dependencies.iter().all(|(_, id)| done.contains(id))
            {
                largest = largest.max(Some((needed_units(sources, index)?.len(), index)));
            }
        }
        if let Some((2.., producer)) = largest {
            artifacts.plan_import_prefix(&requests[&producer].output, output);
        }
    }
    let scratch = pipeline
        .then(|| super::fetch::Temporary::with_prefix(directory, "pipeline"))
        .transpose()?;
    let stage_path = |index| {
        scratch
            .as_ref()
            .map(|dir| dir.0.join(format!("object-{index}.flib")))
    };
    let (finished, completions) = std::sync::mpsc::channel();
    let mut started = done.clone();
    let mut running = 0;
    let mut reservations = BTreeMap::new();
    let mut failure = None;
    let mut diagnosed = false;
    let _pool = crate::backend_workers::open_pool(jobs);
    let mut arrived = BTreeMap::<usize, Request>::new();
    let mut hosts_running = late_hosts.is_some();
    let host_jobs = || {
        host_jobs.as_ref().map_or(0, |slots| {
            slots
                .load(std::sync::atomic::Ordering::Acquire)
                .min(jobs - 1)
        })
    };
    // Host jobs hold their slots in the pool too, so that backends cannot
    // borrow them.
    let mut withheld = host_jobs();
    crate::backend_workers::reserve(withheld);
    std::thread::scope(|scope| -> Result<(), String> {
        if let Some(hosts) = late_hosts {
            let finished = finished.clone();
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    for completed in hosts {
                        let completed = completed.map(Phase::Host);
                        if finished.send((usize::MAX, completed)).is_err() {
                            return;
                        }
                    }
                    let _ = finished.send((usize::MAX, Ok(Phase::HostsFinished)));
                })
                .map_err(|error| format!("cannot wait for host jobs: {error}"))?;
        }
        let one_ready_library = || {
            requests
                .keys()
                .copied()
                .filter(|&index| {
                    index != root
                        && !done.contains(&index)
                        && sources[index]
                            .dependencies
                            .iter()
                            .all(|(_, id)| done.contains(id))
                })
                .take(2)
                .count()
                == 1
        };
        let mut relink_reads = if cfg!(unix)
            && pipeline
            && !library
            && !options.optimized()
            && hosts_ready
            && crate::daemon::serving()
            && jobs >= 4
            && requests.len() - done.len() <= jobs
            && !(options.jit && crate::flib_build::has_sparse_relink(output))
            && std::env::var_os("FLUX_EXPERIMENT_PREFETCH_RELINK").is_some()
            && std::env::var_os("FLUX_EXPERIMENT_RELINK_OBJECT_RANGES").is_some()
            && one_ready_library()
        {
            let published = done
                .iter()
                .map(|index| requests[index].output.as_path())
                .collect();
            struct ReaderSlot;
            impl Drop for ReaderSlot {
                fn drop(&mut self) {
                    crate::backend_workers::unreserve(1);
                }
            }
            crate::backend_workers::reserve(1);
            let slot = ReaderSlot;
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let _slot = slot;
                    PrefetchedRelink::read(output, &published)
                })
                .ok()
        } else {
            None
        };
        loop {
            let slots = host_jobs();
            crate::backend_workers::unreserve(withheld.saturating_sub(slots));
            withheld = withheld.min(slots);
            // Host jobs still compiling keep their part of the job budget.
            let jobs = jobs - withheld;
            if failure.is_none() && !diagnosed {
                let ready = |index: usize, started: &BTreeSet<usize>| {
                    !started.contains(&index)
                        && (!waiting.contains(&index) || arrived.contains_key(&index))
                        && if index == root && !library {
                            done.len() + 1 == requests.len()
                        } else {
                            sources[index]
                                .dependencies
                                .iter()
                                .all(|(_, id)| done.contains(id) || early.contains_key(id))
                        }
                };
                for (&index, request) in &requests {
                    let reading = relink_reads
                        .as_ref()
                        .is_some_and(|worker| !worker.is_finished());
                    if running >= jobs - usize::from(reading) {
                        break;
                    }
                    if !ready(index, &started) {
                        continue;
                    }
                    let request = late_requests.get(&index).map_or(request, |late| {
                        late.get_or_init(|| {
                            let mut request =
                                arrived.get(&index).cloned().unwrap_or(request.clone());
                            for (name, path) in &mut request.externs {
                                let dependency = (sources[index].dependencies.iter())
                                    .find(|(alias, _)| alias == name);
                                if let Some((_, id)) = dependency {
                                    path.clone_from(&request_of(*id).output);
                                }
                            }
                            request
                        })
                    });
                    let prefetched = if index == root
                        && let Some(reader) = relink_reads.take()
                    {
                        reader.join().expect("relink prefetch worker panicked")
                    } else {
                        None
                    };
                    started.insert(index);
                    // When this library is the only runnable job, its borrow checks
                    // and dependency loading can use slots that would otherwise idle.
                    let sole_ready_library = jobs > 1
                        && !shared_outputs
                        && request.library
                        && running == 0
                        && !requests.keys().any(|&other| ready(other, &started));
                    // At the end of a library graph the remaining dependency
                    // can use idle slots before the root becomes ready.
                    let tail_dependency = pipeline
                        && index != root
                        && !started.contains(&root)
                        && started.len() + 1 == requests.len();
                    let producer = specialization_producer == Some(index);
                    let workers = if index == root
                        && let Some(beside) = beside
                    {
                        beside.jobs.min(jobs)
                    } else if tail_dependency
                        || sole_ready_library
                        || producer
                        || (index == root && done.len() + 1 == requests.len())
                    {
                        jobs - running - usize::from(index != root && reading)
                    } else {
                        request.backend_jobs
                    };
                    running += workers;
                    crate::backend_workers::reserve(workers);
                    reservations.insert(index, workers);
                    if index == root && !library {
                        // Every producer succeeded, so their objects can be
                        // published before the executable links them.
                        for (index, path) in std::mem::take(&mut staged) {
                            let output = &request_of(index).output;
                            std::fs::rename(&path, output)
                                .map_err(|e| format!("cannot publish {}: {e}", output.display()))?;
                            artifacts.publish_staged_archive(&path, output);
                        }
                        if let Some(beside) = beside {
                            (beside.libraries_built)();
                        }
                    }
                    let early_inputs = if let Some(dir) = &scratch
                        && (index != root || library)
                    {
                        let artifact = |id: usize| {
                            if done.contains(&id) {
                                staged.get(&id).unwrap_or(&request_of(id).output).clone()
                            } else {
                                early[&id].clone()
                            }
                        };
                        let externs: Vec<_> = sources[index]
                            .dependencies
                            .iter()
                            .map(|(alias, id)| (alias.clone(), artifact(*id)))
                            .collect();
                        let files: Vec<_> = needed_units(sources, index)?
                            .into_iter()
                            .filter(|&id| id != index)
                            .map(artifact)
                            .collect();
                        Some((
                            externs,
                            files,
                            dir.0.join(format!("metadata-{index}.flib")),
                            dir.0.join(format!("object-{index}.flib")),
                            dir.0.as_path(),
                        ))
                    } else {
                        None
                    };
                    let prepare_specializations = &prepare_specializations;
                    let finished = finished.clone();
                    // Compilation used to run on a process's main thread.
                    // Recursive parsing and evaluation need more than the
                    // default 2 MiB Rust worker stack.
                    std::thread::Builder::new()
                        .stack_size(8 * 1024 * 1024)
                        .spawn_scoped(scope, move || {
                            let mut completion = JobCompletion {
                                sender: finished,
                                index,
                                result: None,
                            };
                            // Every library is finished and published when the
                            // executable starts, so their specializations can
                            // be prepared from the final archives.
                            let specializations = (index == root)
                                .then(|| {
                                    specialization_producer.and_then(|producer| {
                                        prepare_specializations(producer, workers)
                                    })
                                })
                                .flatten();
                            let checked_artifact = checked_artifact(index);
                            // Each job owns its source/dependency state and creates
                            // solver scopes on this thread. Only immutable builtins
                            // and the synchronized interners are shared across jobs.
                            let result =
                                if let Some((externs, paths, metadata, output, directory)) =
                                    early_inputs
                                {
                                    let paths: Vec<_> =
                                        paths.iter().map(PathBuf::as_path).collect();
                                    let publish = |ready: PipelineMetadata<'_>| {
                                        let path = match ready {
                                            PipelineMetadata::Encoded(bytes) => {
                                                crate::flib::write_cache(&metadata, bytes)
                                                    .map_err(|e| e.to_string())?;
                                                metadata.clone()
                                            }
                                            PipelineMetadata::StagedArchive(path) => {
                                                artifacts.stage_archive(path);
                                                path.to_owned()
                                            }
                                        };
                                        if request.timings {
                                            eprintln!("Metadata ready {}", request.name);
                                        }
                                        crate::backend_workers::release_helpers();
                                        let _ = completion
                                            .sender
                                            .send((index, Ok(Phase::Metadata(path))));
                                        Ok(())
                                    };
                                    let publish: &PublishMetadata<'_> = &publish;
                                    compile_request_pipelined(
                                        request,
                                        artifacts,
                                        Some(&paths),
                                        &externs,
                                        Some(PipelinedLibrary {
                                            directory,
                                            output: &output,
                                            publish: (index != root).then_some(publish),
                                            sync_cache,
                                            transient: false,
                                            projected_root: None,
                                        }),
                                        workers,
                                        ExecutableCaches {
                                            checked_artifact,
                                            ..ExecutableCaches::default()
                                        },
                                    )
                                } else {
                                    dependency_files(index).and_then(|files| {
                                        let lock = shared_outputs
                                            .then(|| artifacts.output_lock(&request.output));
                                        let _guard = lock.as_ref().map(|lock| {
                                            lock.lock().expect("shared host output lock poisoned")
                                        });
                                        compile_request(
                                            request,
                                            artifacts,
                                            Some(&files),
                                            workers,
                                            ExecutableCaches {
                                                specializations,
                                                relink: prefetched,
                                                checked_artifact,
                                            },
                                        )
                                    })
                                };
                            completion.result = Some(result.map(Phase::Finished));
                        })
                        .map_err(|error| format!("cannot start compiler unit: {error}"))?;
                }
            }
            // An idle graph can still be waiting for a host.
            if running == 0 && (!hosts_running || failure.is_some() || diagnosed) {
                break;
            }
            let (index, result) = completions.recv().map_err(|e| e.to_string())?;
            match result {
                Ok(Phase::Host(completed)) => {
                    for (index, source) in completed {
                        let Some(expected) = requests.get(&index) else {
                            continue;
                        };
                        let request = Request::new(&source, options).and_then(|request| {
                            let mut request = Request {
                                externs: expected.externs.clone(),
                                library: expected.library,
                                metadata_only: expected.metadata_only,
                                ..request
                            };
                            request.output = request.library_output(directory, None)?;
                            Ok(request)
                        });
                        match request {
                            Ok(request) => {
                                arrived.insert(index, request);
                            }
                            Err(error) => {
                                failure.get_or_insert(error);
                            }
                        }
                    }
                    continue;
                }
                Ok(Phase::HostsFinished) => {
                    hosts_running = false;
                    if (waiting.iter())
                        .any(|index| requests.contains_key(index) && !arrived.contains_key(index))
                    {
                        failure.get_or_insert("a build script or macro host failed".into());
                    }
                    continue;
                }
                // Only the thread that waits for the hosts has no unit.
                Err(error) if index == usize::MAX => {
                    failure.get_or_insert(error);
                    continue;
                }
                _ => {}
            }
            if let Ok(Phase::Metadata(path)) = result {
                // The producer has metadata consumers can read. All of
                // its helpers have joined before the publication callback.
                let workers = reservations
                    .get_mut(&index)
                    .expect("publishing job has a reservation");
                running -= *workers - 1;
                crate::backend_workers::unreserve(*workers - 1);
                *workers = 1;
                early.insert(index, path);
                continue;
            }
            let reserved = reservations
                .remove(&index)
                .expect("finished job has a reservation");
            running -= reserved;
            crate::backend_workers::unreserve(reserved);
            match result {
                Ok(Phase::Finished(true)) => {
                    if let Some(path) = stage_path(index)
                        && path.is_file()
                    {
                        staged.insert(index, path);
                    }
                    done.insert(index);
                }
                Ok(Phase::Finished(false)) => {
                    eprintln!("compilation of {} failed", sources[index].name);
                    diagnosed = true;
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
                Ok(Phase::Metadata(_) | Phase::Host(_) | Phase::HostsFinished) => unreachable!(),
            }
        }
        Ok(())
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    if diagnosed {
        return Ok(ExitCode::FAILURE);
    }
    if done.len() != needed.len() {
        return Err("build units depend on each other in a cycle".into());
    }
    // A worker can finish against metadata from a producer whose backend
    // later fails. Publish these archives only after all producers succeed.
    for (index, path) in staged {
        let output = &request_of(index).output;
        std::fs::rename(&path, output)
            .map_err(|e| format!("cannot publish {}: {e}", output.display()))?;
    }
    if library && !check {
        let request = request_of(root);
        let files = dependency_files(root)?;
        if !shared_outputs && crate::flib_build::supports_dependency_specializations(options) {
            crate::backend_workers::with_limit(jobs, || {
                crate::flib_build::prepare_library_specializations(
                    &request.output,
                    &files,
                    artifacts,
                    options,
                    None,
                )
            });
        }
        if !crate::flib_build::is_fresh_with_capability(
            &sources[root],
            output,
            options,
            ExternalLibraries {
                externs: &request.externs,
                dependency_files: Some(&files),
                cache: Some(artifacts),
            },
            CrateType::Lib,
            false,
            artifacts,
        )? {
            let bytes = std::fs::read(&request.output).map_err(|e| e.to_string())?;
            crate::flib::write_atomic(output, &bytes).map_err(|e| e.to_string())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Reports libraries that need no work, and repeats their warnings.
fn print_fresh(requests: &BTreeMap<usize, Request>, libraries: &BTreeSet<usize>) {
    let mut status = String::new();
    for index in libraries {
        requests[index].append_fresh_status(&mut status);
    }
    if !status.is_empty() {
        eprint!("{status}");
    }
}

/// Gives each library that has no checked archive the archive of an earlier
/// build, which checked the same source on the way to its object. Returns
/// those libraries.
///
/// A library takes the archive only if the build itself would find it fresh
/// and if all dependencies of the library took theirs, because an archive
/// names the exact dependency archives that it was checked against. A library
/// with a checked archive keeps using that one, so that its dependents do not
/// see another interface each time a check follows a build.
fn take_built_libraries(
    requests: &mut BTreeMap<usize, Request>,
    sources: &[SourceInput],
    outputs: &Path,
    directory: &Path,
    options: BuildOptions,
    whole_program: bool,
    jobs: usize,
) -> Result<BTreeSet<usize>, String> {
    let mut built = BTreeMap::<usize, Request>::new();
    for (&index, request) in requests.iter() {
        if !request.library || request.output.is_file() {
            continue;
        }
        let externs = (sources[index].dependencies.iter())
            .map(|(name, id)| Some((name.clone(), built.get(id)?.output.clone())))
            .collect::<Option<_>>();
        let Some(externs) = externs else { continue };
        let mut candidate = Request {
            check: false,
            metadata_only: whole_program,
            externs,
            ..request.clone()
        };
        candidate.output = candidate.library_output(directory, None)?;
        if candidate.output.is_file() {
            built.insert(index, candidate);
        }
    }
    if built.is_empty() {
        return Ok(BTreeSet::new());
    }
    let files = |index| -> Result<Vec<&Path>, String> {
        Ok(needed_units(sources, index)?
            .into_iter()
            .filter(|&dependency| dependency != index)
            .map(|dependency| built[&dependency].output.as_path())
            .collect())
    };
    load_dependencies_ahead(requests, sources, |index| {
        &built.get(&index).unwrap_or(&requests[&index]).output
    })?;
    let none = BTreeSet::new();
    let fresh = preflight::libraries(&built, sources, outputs, options, jobs, &files, &none, None);
    for &index in &fresh {
        requests.insert(index, built[&index].clone());
    }
    let outputs: BTreeMap<_, _> = (requests.iter())
        .map(|(&index, request)| (index, request.output.clone()))
        .collect();
    for (&index, request) in requests.iter_mut() {
        for ((_, path), (_, id)) in request.externs.iter_mut().zip(&sources[index].dependencies) {
            path.clone_from(&outputs[id]);
        }
    }
    Ok(fresh)
}

/// Loads the dependencies of the first edited crate while the request checks
/// the others, if its job reads only metadata. `output` is the archive that
/// each dependency is expected to have. Each crate follows its dependencies,
/// so those of the first edited one are likely to be fresh.
fn load_dependencies_ahead<'a>(
    requests: &BTreeMap<usize, Request>,
    sources: &[SourceInput],
    output: impl Fn(usize) -> &'a PathBuf,
) -> Result<(), String> {
    // After a build, a check first compares the archives that the build left.
    let edited = |index, request: &Request| {
        crate::compile_ahead::is_edited(&request.output)
            || crate::compile_ahead::is_edited(output(index))
    };
    let Some((&index, request)) = requests.iter().find(|&(&index, request)| {
        (request.library || request.metadata_only) && edited(index, request)
    }) else {
        return Ok(());
    };
    let direct = sources[index].dependencies.iter().map(|(_, id)| *id);
    let mut files = needed_units(sources, index)?;
    files.remove(&index);
    crate::compile_ahead::load_dependencies(
        &request.output,
        direct.map(|id| output(id).clone()).collect(),
        files.into_iter().map(|id| output(id).clone()).collect(),
    );
    Ok(())
}

fn needed_units(sources: &[SourceInput], root: usize) -> Result<BTreeSet<usize>, String> {
    let mut needed = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(index) = pending.pop() {
        if !needed.insert(index) {
            continue;
        }
        let source = sources.get(index).ok_or("missing build unit")?;
        for (_, dependency) in &source.dependencies {
            if *dependency >= index {
                return Err("build units are not in dependency order".into());
            }
            pending.push(*dependency);
        }
    }
    Ok(needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panicking_job_notifies_scheduler() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _completion = JobCompletion::<bool> {
                sender,
                index: 7,
                result: None,
            };
            panic!("test compiler job panic");
        });
        let (index, result) = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(index, 7);
        assert_eq!(result.unwrap_err(), "compiler unit panicked");
        assert!(worker.join().is_err());
    }

    #[test]
    fn completed_job_reports_its_result_once() {
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(JobCompletion {
            sender,
            index: 3,
            result: Some(Ok(true)),
        });
        assert_eq!(receiver.recv().unwrap(), (3, Ok(true)));
        assert!(receiver.recv().is_err());
    }

    #[test]
    fn library_output_differentiates_features_and_profile_flags() {
        let dir = Path::new("/tmp/deps");
        let base_source = SourceInput::standalone(Path::new("/tmp/lib.rs"), "demo");
        let base_opts = BuildOptions {
            optimize: false,
            fast_build: false,
            optimize_build_script: false,
            timings: false,
            debug_assertions: Some(true),
            panic_strategy: flux_syntax::PanicStrategy::Abort,
            codegen_units: None,
            lto: false,
            strip: None,
            jit: false,
        };
        let base = Request::new(&base_source, base_opts)
            .unwrap()
            .library_output(dir, None)
            .unwrap();

        let mut with_feature = SourceInput::standalone(Path::new("/tmp/lib.rs"), "demo");
        with_feature
            .cfg
            .values
            .push((Symbol::intern("feature"), Symbol::intern("extra")));
        let feat = Request::new(&with_feature, base_opts)
            .unwrap()
            .library_output(dir, None)
            .unwrap();
        assert_ne!(base, feat);

        let no_debug_assert = Request::new(
            &base_source,
            BuildOptions {
                debug_assertions: Some(false),
                ..base_opts
            },
        )
        .unwrap()
        .library_output(dir, None)
        .unwrap();
        assert_ne!(base, no_debug_assert);

        let release = Request::new(
            &base_source,
            BuildOptions {
                optimize: true,
                ..base_opts
            },
        )
        .unwrap()
        .library_output(dir, None)
        .unwrap();
        assert_ne!(base, release);

        let fast = Request::new(
            &base_source,
            BuildOptions {
                fast_build: true,
                ..base_opts
            },
        )
        .unwrap()
        .library_output(dir, None)
        .unwrap();
        assert_ne!(base, fast);
        assert_ne!(release, fast);
    }
}
