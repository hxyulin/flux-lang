//! Flux build-script compilation and native host preparation.
mod check_hosts;
mod script_cache;
mod toolchain_cache;
pub(super) use check_hosts::prefetch as prefetch_hosts;

use super::{Domain, Options, Plan, PlannedPackage, Result, Target};
use crate::build::{CompileRequest, SourceInput};
use crate::flib::executable::Stamp;
use crate::flib::semantic::FreshArtifacts;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
struct ScriptOutput {
    cfgs: Vec<String>,
    check_cfgs: Vec<String>,
    environment: BTreeMap<String, String>,
    metadata: BTreeMap<String, String>,
    /// `-l` and `-L` requests, as rustc reads them.
    linker: Vec<(String, String)>,
    /// `rustc-link-arg` arguments for the package's binaries: for every
    /// binary (`None`), or for the one named.
    link_args: Vec<(Option<String>, String)>,
    out_dir: PathBuf,
}
#[derive(Clone, Default, Serialize)]
struct Output {
    artifact: Option<PathBuf>,
    script: Option<ScriptOutput>,
    /// A probe can still be discarded after parsing a cached script.
    #[serde(skip)]
    pending_warnings: String,
    #[serde(skip)]
    macros: Option<Vec<flux_hir::ProcMacro>>,
    #[serde(skip)]
    rustc_command: Option<Arc<Command>>,
}
#[derive(Serialize)]
struct Prepared<'a> {
    version: u32,
    kind: &'static str,
    rustc: String,
    macro_host_compiler: &'static str,
    plan: &'a Plan,
    outputs: Vec<Output>,
}

/// Starts SDK discovery while the planner validates the last plan's inputs.
pub(super) fn prefetch_host_sdk<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    plan: &Plan,
    options: &Options,
) -> Option<std::thread::ScopedJoinHandle<'scope, Option<PathBuf>>> {
    (cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && options.jobs != Some(1)
        && matches!(
            options.macro_host_compiler,
            crate::package::MacroHostCompiler::Flux
        )
        && crate::daemon::serving()
        && std::env::var_os("SDKROOT").is_none_or(|root| root.is_empty())
        && plan.units.iter().any(|unit| {
            unit.domain == Domain::Host
                && matches!(unit.target.kind.as_str(), "build-script" | "proc-macro")
        }))
    .then(|| scope.spawn(crate::host_cache::discover_sdk_for_probe))
}

/// The links whose files this request is going to check: the one of its host
/// tools, unless `hosts_checked`, and the one of its executables.
pub(super) fn native_links(
    plan: &Plan,
    options: &Options,
    build: Option<crate::BuildOptions>,
    hosts_checked: bool,
) -> Vec<flux_codegen::NativeLink> {
    let flux_hosts = matches!(
        options.macro_host_compiler,
        crate::package::MacroHostCompiler::Flux
    );
    let hosts = !hosts_checked
        && plan.units.iter().any(|unit| {
            unit.target.kind == "build-script"
                || (flux_hosts && unit.domain == Domain::Host && unit.target.kind == "proc-macro")
        });
    let default = flux_codegen::NativeLink::default;
    let mut links: Vec<_> = hosts.then(default).into_iter().collect();
    let executable = !options.check_mode
        && (plan.root_units.iter()).any(|&root| plan.units[root].target.kind != "lib");
    if let Some(build) = build.filter(|_| executable) {
        let profile = crate::cargo::Profile::select(plan.profiles.as_ref(), build.optimized());
        // The build reports an invalid profile itself.
        let panic_strategy = if options.test_mode {
            Some(flux_syntax::PanicStrategy::Unwind)
        } else {
            profile.panic_strategy().ok()
        };
        links.extend(panic_strategy.map(|panic_strategy| {
            crate::BuildOptions {
                panic_strategy,
                ..build
            }
            .native_link(&default())
        }));
    }
    links
}

/// Prepares host tools, then builds the plan's binary when `build` is given.
/// `start`, set when timings are requested, is when planning began.
pub(super) fn run<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    plan: Arc<Plan>,
    options: &Options,
    build: Option<crate::BuildOptions>,
    start: Option<std::time::Instant>,
    sdk: Option<std::thread::ScopedJoinHandle<'scope, Option<PathBuf>>>,
    hosts: Option<std::thread::ScopedJoinHandle<'scope, Option<check_hosts::Prefetched>>>,
) -> Result<ExitCode> {
    let requested_build = build;
    let native_macros = matches!(
        options.macro_host_compiler,
        crate::package::MacroHostCompiler::Flux
    );
    let mut rustc_units = BTreeSet::new();
    for (id, unit) in plan.units.iter().enumerate() {
        if !native_macros && unit.domain == Domain::Host && unit.target.kind == "proc-macro" {
            rustc_dependencies(&plan, id, &mut rustc_units);
        }
    }
    let jobs = options.jobs.map_or_else(
        || std::thread::available_parallelism().map_or(1, |n| n.get()),
        |n| n as usize,
    );
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let prefetch_server = jobs > 1
        && build.is_some()
        && !native_macros
        && plan.units.iter().any(|unit| {
            unit.domain == Domain::Target
                && unit
                    .dependencies
                    .iter()
                    .any(|(_, id)| plan.units[*id].target.kind == "proc-macro")
        });
    // The profile, output directory and dependency order do not need rustc's
    // identity. Resolve it while preparing them, then check it before any work.
    enum Identity<'scope> {
        Ready(HostToolchain<'scope>),
        Pending(std::thread::ScopedJoinHandle<'scope, Result<HostToolchain<'scope>>>),
    }
    let identity = match (rustc_units.is_empty(), jobs > 1) {
        (true, _) => Identity::Ready(HostToolchain {
            rustc,
            version: String::new(),
            server: None,
        }),
        (false, false) => Identity::Ready(host_rustc_identity(scope, &rustc, None)?),
        (false, true) => Identity::Pending({
            let cache = prefetch_server.then(|| {
                plan.workspace_root
                    .join("target/flux/native-host/rustc-queries-v1")
            });
            scope.spawn(move || host_rustc_identity(scope, &rustc, cache.as_deref()))
        }),
    };
    // Build scripts and the target graph follow the Cargo profile: `release`
    // with `--release`, `dev` otherwise. An explicit setting overrides it.
    let command_options = options;
    let optimize = build.is_some_and(|b| b.optimized());
    let profile = crate::cargo::Profile::select(plan.profiles.as_ref(), optimize);
    let host_profile = (!rustc_units.is_empty())
        .then(|| RustcHostProfile::read(&profile))
        .transpose()?;
    let debug_assertions = match build.and_then(|b| b.debug_assertions) {
        Some(enabled) => enabled,
        None => profile.debug_assertions()?,
    };
    let panic_strategy = if options.test_mode {
        flux_syntax::PanicStrategy::Unwind
    } else {
        profile.panic_strategy()?
    };
    let shared_build_scripts = shared_build_scripts(&plan);
    if build.is_some() {
        crate::builtins::select_for_strategy(panic_strategy)?;
    } else if !shared_build_scripts.is_empty() {
        // Direct-source and shared-library workers must agree on the
        // builtins before either can enter the compiler.
        crate::builtins::select_for_strategy(flux_syntax::PanicStrategy::Abort)?;
    }
    let _strategy = crate::builtins::strategy_scope(panic_strategy)?;
    crate::compile_ahead::built_ins_selected(panic_strategy);
    let codegen_units = profile.codegen_units()?;
    let lto = profile.lto()?;
    let strip = profile.strip()?;
    let build = build.map(|b| crate::BuildOptions {
        panic_strategy,
        debug_assertions: Some(debug_assertions),
        codegen_units,
        lto,
        strip,
        ..b
    });
    let cfg = crate::target::cfg_with_panic(debug_assertions, panic_strategy)?
        .into_iter()
        .chain(plan.configuration.cfgs.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n");
    // Stable paths: outputs depend only on their inputs, and fresh rustc
    // artifacts from an earlier preparation are reused.
    let directory_started = start.map(|_| std::time::Instant::now());
    let root = plan.workspace_root.join("target/flux/native-host");
    std::fs::create_dir_all(root.join("deps")).map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let (lock, mut prefetched_hosts) = hosts
        .and_then(|worker| worker.join().expect("host validation worker panicked"))
        .filter(|probe| Arc::ptr_eq(&probe.plan, &plan) && probe.root == root && probe.jobs == jobs)
        .map_or((None, None), |probe| {
            (Some(probe.lock), Some(probe.outputs))
        });
    let _lock = match lock {
        Some(lock) => lock,
        None => lock_directory(&root)?,
    };
    if clean_stages(&plan.workspace_root.join("target/flux")) {
        // Build scripts may observe a staging directory removed here.
        prefetched_hosts = None;
    }
    if let Some(started) = directory_started {
        eprintln!(
            "{:<38}  {:>10.2?}",
            "lock and stage cleanup",
            started.elapsed()
        );
    }
    let selected: Vec<bool> = (plan.units.iter().enumerate())
        .map(|(index, unit)| {
            unit.domain == Domain::Host
                && (unit.target.kind == "build-script"
                    || unit.target.kind == "proc-macro"
                    || rustc_units.contains(&index))
        })
        .collect();
    let serial_macro_hosts = native_macros
        && plan
            .units
            .iter()
            .any(|unit| unit.target.kind == "proc-macro");
    let waits: Vec<Vec<usize>> = (0..plan.units.len())
        .map(|index| {
            let mut waits = prerequisites(&plan, index);
            let kind = plan.units[index].target.kind.as_str();
            if kind == "build-script" || (native_macros && kind == "proc-macro") {
                flux_host_prerequisites(&plan, index, &mut waits);
            }
            waits
        })
        .collect();
    let mut outputs: Vec<Output> = plan.units.iter().map(|_| Output::default()).collect();
    let mut done: Vec<bool> = selected.iter().map(|s| !s).collect();
    let mut started = done.clone();
    let mut reservations = vec![0; plan.units.len()];
    let HostToolchain {
        rustc,
        version,
        server,
    } = match identity {
        Identity::Ready(toolchain) => toolchain,
        Identity::Pending(pending) => pending.join().expect("rustc identity worker panicked")?,
    };
    let early_root = build.filter(|_| {
        jobs > 1
            && !options.check_mode
            && !native_macros
            && selected.iter().any(|&host| host)
            && plan
                .root_units
                .iter()
                .all(|&root| plan.units[root].target.kind == "lib")
    });
    let early_parent = early_root.map(|options| {
        plan.workspace_root
            .join("target/flux")
            .join(options.profile_name())
    });
    let mut early_stage = None;
    let mut early_libraries = BTreeMap::new();
    let mut early_considered = BTreeSet::new();
    let early_artifacts = early_parent.as_deref().map(FreshArtifacts::for_outputs);
    let host_artifacts = FreshArtifacts::for_outputs(&root);
    let host_link_inputs =
        crate::host_cache::LinkInputs::new(serial_macro_hosts && early_root.is_none());
    let mut parallel_fresh_hosts = serial_macro_hosts && jobs > 1;
    let (finished, completions) = std::sync::mpsc::channel::<(usize, Result<Option<Output>>)>();
    let host = HostSettings {
        version: &version,
        cfg: &cfg,
        rustc: &rustc,
        native_macros,
        debug_assertions,
        release: optimize,
        jobs,
        compile_jobs: 1,
        optimize_scripts: options.optimize_build_scripts,
        timings: start.is_some(),
        shared_dependencies: false,
        artifacts: &host_artifacts,
        link_inputs: &host_link_inputs,
    };
    let batch_hosts = native_macros
        && jobs > 1
        && shared_build_scripts.is_empty()
        && crate::daemon::serving()
        && selected.iter().any(|&selected| selected)
        && selected.iter().enumerate().all(|(index, selected)| {
            !*selected
                || waits[index]
                    .iter()
                    .all(|&id| plan.units[id].target.kind != "proc-macro")
        });
    let plan_ref = plan.as_ref();
    let output_root = root.as_path();
    let macro_server = OnceLock::new();
    let host_started = start.map(|_| std::time::Instant::now());
    let graph_jobs = jobs / 2;
    let mut early_graph = (batch_hosts
        && options.check_mode
        && !options.test_mode
        && options.run_args.is_none()
        && plan.root_units.len() == 1
        && std::env::var_os("FLUX_EXPERIMENT_OVERLAP_CHECK_HOSTS").is_some())
    .then(|| super::build::check_graph::prefetch(scope, graph_jobs))
    .flatten();
    let host_probe_jobs = if early_graph.is_some() {
        jobs - graph_jobs
    } else {
        jobs
    };
    let hosts_were_prefetched = prefetched_hosts.is_some();
    if hosts_were_prefetched && start.is_some() {
        eprintln!("validated host inputs during plan validation");
    }
    let checked_hosts = prefetched_hosts.or_else(|| {
        batch_hosts
            .then(|| {
                // Only the read-only batch can use an early SDK observation.
                // If a job needs to run, the scheduler resolves its own inputs.
                let mut probing = crate::host_cache::LinkInputs::new(serial_macro_hosts);
                let link_inputs = match sdk
                    .and_then(|worker| worker.join().expect("SDK discovery worker panicked"))
                {
                    Some(sdk) => {
                        probing.set_sdk(sdk);
                        &probing
                    }
                    None => host.link_inputs,
                };
                let probe = HostSettings {
                    link_inputs,
                    ..host
                };
                check_hosts::reuse(&plan, &selected, &root, &probe, host_probe_jobs)
            })
            .flatten()
    });
    let reused_hosts = if let Some(checked) = checked_hosts {
        outputs = checked;
        started.fill(true);
        done.fill(true);
        if start.is_some() {
            let action = if options.check_mode { "check" } else { "build" };
            eprintln!("reused native {action} host inputs");
            if early_graph.is_some() && !hosts_were_prefetched {
                eprintln!("started check graph validation during host validation");
            }
        }
        let mut status = String::new();
        for (index, &selected) in selected.iter().enumerate() {
            if selected {
                append_fresh_host(&mut status, &plan, index, &outputs[index]);
            }
        }
        eprint!("{status}");
        true
    } else {
        false
    };
    if !reused_hosts && let Some(graph) = early_graph.take() {
        // A host job can regenerate inputs after the probe read them.
        let _ = graph.current();
    }
    // Fresh Flux hosts are checked one at a time, in plan order, and share
    // one observation of the link inputs. The first host that has to compile
    // or run moves the rest to workers: from then on, independent hosts run
    // together, as Cargo runs them, and each captures its own link inputs.
    let mut parallel_hosts = false;
    // A macro host compiles its entire source graph on one thread and keeps
    // it in memory. Limit the graphs that are live at once.
    let host_graph_limit = (jobs / 4).max(2);
    let mut host_graphs = 0;
    // Workers can share SDK discovery, but must capture their own link inputs.
    let worker_inputs = crate::host_cache::LinkInputs::new(false);
    // A build script decides the configuration and the generated sources of
    // its own package, and a macro host supplies the exports of its crate. In
    // a build that has to compile a host, the target graph starts beside the
    // host jobs and shares the job budget with them. A crate there waits for
    // its own host only, as in Cargo.
    let overlap_root = build.filter(|_| {
        native_macros
            && jobs > 1
            && !options.check_mode
            && !options.test_mode
            && plan.root_units.len() == 1
            && plan.units[plan.root_units[0]].target.kind != "proc-macro"
    });
    // The root's own script configures the root. A script with a `links` key
    // usually asks for native libraries, which changes how every library is
    // compiled. The target graph waits for those scripts.
    let decides_root = |index: usize| {
        let unit = &plan_ref.units[index];
        unit.target.kind == "build-script"
            && (plan_ref.packages[unit.package].links.is_some()
                || (plan_ref.root_units.iter())
                    .any(|&root| plan_ref.units[root].package == unit.package))
    };
    let links =
        |output: &Output| (output.script.as_ref()).is_some_and(|script| !script.linker.is_empty());
    let mut target_graph = None;
    // Set when a script asked for a native library after the graph started.
    let mut outdated_graph = false;
    type HostOutputs = std::sync::mpsc::Sender<(usize, Output)>;
    let mut late_hosts: Option<(HostOutputs, Arc<std::sync::atomic::AtomicUsize>)> = None;
    let mut host_capacity = jobs;
    let outer = scope;
    let hosts_result = std::thread::scope(|scope| -> Result<()> {
        let mut running = 0;
        let mut failure = None;
        let mut early_failure = None;
        let mut received = None;
        loop {
            for (index, result) in received.take().into_iter().chain(completions.try_iter()) {
                running -= std::mem::take(&mut reservations[index]);
                if native_macros && plan.units[index].target.kind == "proc-macro" {
                    host_graphs -= 1;
                }
                match result {
                    Ok(output) => {
                        if let Some(output) = output {
                            outputs[index] = output;
                        }
                        done[index] = true;
                        if links(&outputs[index])
                            && let Some((hosts, host_jobs)) = late_hosts.take()
                        {
                            // The graph ends when no host can report to it.
                            outdated_graph = true;
                            release_host_jobs(&host_jobs, 0);
                            drop(hosts);
                        }
                        if let Some((hosts, host_jobs)) = &late_hosts {
                            let remaining = (0..plan.units.len())
                                .filter(|&index| selected[index] && !done[index])
                                .count();
                            host_capacity = host_capacity.min(remaining);
                            release_host_jobs(host_jobs, host_capacity);
                            let _: std::result::Result<_, _> =
                                hosts.send((index, outputs[index].clone()));
                        }
                    }
                    Err(error) => {
                        if early_considered.contains(&index) {
                            early_failure.get_or_insert(error);
                        } else {
                            failure.get_or_insert(error);
                        }
                    }
                }
            }
            if failure.is_none() {
                let ready = |started: &[bool], index: usize| {
                    !started[index] && waits[index].iter().all(|d| done[*d])
                };
                let script = |index: usize| plan.units[index].target.kind == "build-script";
                for index in 0..plan.units.len() {
                    if running == jobs {
                        break;
                    }
                    if script(index) || native_macros || !ready(&started, index) {
                        continue;
                    }
                    let work = match rustc_unit(
                        &plan,
                        &outputs,
                        index,
                        &root,
                        &rustc,
                        &version,
                        host_profile.as_ref().expect("rustc host unit selected"),
                    ) {
                        Ok(work) => work,
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    };
                    let proc_macro = plan.units[index].target.kind == "proc-macro";
                    started[index] = true;
                    running += 1;
                    reservations[index] = 1;
                    let sender = finished.clone();
                    scope.spawn(move || {
                        let mut completion = super::build::JobCompletion {
                            sender,
                            index,
                            result: None,
                        };
                        completion.result = Some(work.run(proc_macro).map(Some));
                    });
                }
                if failure.is_none() {
                    if serial_macro_hosts && !parallel_hosts {
                        if let Some(index) = (0..plan.units.len()).find(|&i| ready(&started, i)) {
                            // A host without a directory was never built.
                            if jobs > 1
                                && (host.link_inputs.cleared()
                                    || matches!(
                                        root.join(unit_name(&plan, index, &version)).try_exists(),
                                        Ok(false)
                                    ))
                            {
                                parallel_hosts = true;
                                if start.is_some() {
                                    eprintln!("scheduling native hosts in parallel");
                                }
                                continue;
                            }
                            if parallel_fresh_hosts {
                                let ready: Vec<_> = (0..plan.units.len())
                                    .filter(|&index| ready(&started, index))
                                    .take(jobs)
                                    .collect();
                                if let [first, rest @ ..] = ready.as_slice()
                                    && !rest.is_empty()
                                {
                                    let probe = |index| {
                                        let host = HostSettings {
                                            shared_dependencies: shared_build_scripts
                                                .contains(&index),
                                            ..host
                                        };
                                        flux_unit(
                                            &plan,
                                            &outputs,
                                            index,
                                            &root,
                                            &host,
                                            HostJob::Probe,
                                        )
                                        .ok()
                                        .flatten()
                                    };
                                    let fresh = std::thread::scope(|scope| {
                                        let workers: Vec<_> = rest
                                            .iter()
                                            .map(|&index| scope.spawn(move || probe(index)))
                                            .collect();
                                        let first = probe(*first);
                                        std::iter::once(first)
                                            .chain(workers.into_iter().map(|worker| {
                                                worker
                                                    .join()
                                                    .expect("host freshness worker panicked")
                                            }))
                                            .collect::<Vec<_>>()
                                    });
                                    // Accept the hosts before the first miss. The
                                    // miss and the rest run in the ordinary order,
                                    // because a running script can change the
                                    // inputs of the hosts after it.
                                    parallel_fresh_hosts = fresh.iter().all(Option::is_some);
                                    let mut status = String::new();
                                    for (index, output) in ready
                                        .into_iter()
                                        .zip(fresh.into_iter().map_while(|host| host))
                                    {
                                        append_checked_host(&mut status, &plan, index, &output);
                                        outputs[index] = output;
                                        started[index] = true;
                                        done[index] = true;
                                    }
                                    eprint!("{status}");
                                    continue;
                                }
                            }
                            started[index] = true;
                            let host = HostSettings {
                                shared_dependencies: shared_build_scripts.contains(&index),
                                compile_jobs: jobs.min(4),
                                ..host
                            };
                            match flux_unit(&plan, &outputs, index, &root, &host, HostJob::Build) {
                                Ok(Some(output)) => {
                                    outputs[index] = output;
                                    done[index] = true;
                                }
                                Ok(None) => unreachable!("host job did not compile"),
                                Err(error) => failure = Some(error),
                            }
                            continue;
                        }
                    } else {
                        // Macro hosts take the longest and target crates
                        // wait for them, so they start before ready scripts.
                        let mut ready_hosts: Vec<_> = (0..plan.units.len())
                            .filter(|&index| {
                                (script(index) || parallel_hosts) && ready(&started, index)
                            })
                            .collect();
                        ready_hosts.sort_by_key(|&index| script(index));
                        let ready_count = ready_hosts.len();
                        // The target graph can start beside these scripts and
                        // lends them its idle slots.
                        let beside_graph = overlap_root.is_some()
                            && (0..plan.units.len()).all(|index| {
                                !selected[index] || done[index] || !decides_root(index)
                            });
                        for (position, index) in ready_hosts.into_iter().enumerate() {
                            if running >= host_capacity {
                                break;
                            }
                            let shared_dependencies = shared_build_scripts.contains(&index);
                            let compile_jobs = if !script(index) {
                                if host_graphs == host_graph_limit {
                                    continue;
                                }
                                host_graphs += 1;
                                // The target graph lends its idle slots to the
                                // hosts. Without it only hosts can run.
                                if overlap_root.is_some() {
                                    1
                                } else {
                                    ((jobs - running) / (ready_count - position)).clamp(1, 8)
                                }
                            } else {
                                // Leave a slot for each other ready script, and
                                // most of them for target crates that can start.
                                let other_scripts = ready_count - position - 1;
                                let most = if beside_graph {
                                    1
                                } else if shared_dependencies {
                                    4
                                } else {
                                    jobs / 4
                                };
                                (jobs - running)
                                    .saturating_sub(other_scripts)
                                    .clamp(1, most.clamp(1, 4))
                            };
                            // The worker reads completed outputs. The coordinator
                            // publishes this host's output only after it succeeds.
                            let inputs = outputs.clone();
                            let host = HostSettings {
                                shared_dependencies,
                                compile_jobs,
                                link_inputs: if parallel_hosts {
                                    &worker_inputs
                                } else {
                                    host.link_inputs
                                },
                                ..host
                            };
                            let sender = finished.clone();
                            std::thread::Builder::new()
                                .stack_size(8 * 1024 * 1024)
                                .spawn_scoped(scope, move || {
                                    let mut completion = super::build::JobCompletion {
                                        sender,
                                        index,
                                        result: None,
                                    };
                                    completion.result = Some(flux_unit(
                                        plan_ref,
                                        &inputs,
                                        index,
                                        output_root,
                                        &host,
                                        HostJob::Build,
                                    ));
                                })
                                .map_err(|error| format!("cannot start native host: {error}"))?;
                            started[index] = true;
                            running += compile_jobs;
                            reservations[index] = compile_jobs;
                        }
                    }
                }
            }
            if failure.is_none()
                && early_failure.is_none()
                && running != 0
                && let Some(options) = early_root
            {
                let parent = early_parent.as_deref().expect("early target directory");
                let artifacts = early_artifacts.as_ref().expect("early target cache");
                for (index, unit) in plan.units.iter().enumerate() {
                    if running == jobs {
                        break;
                    }
                    if unit.domain != Domain::Target
                        || unit.target.kind != "lib"
                        || !unit.dependencies.is_empty()
                        || plan.root_units.contains(&index)
                        || !waits[index].iter().all(|&dependency| done[dependency])
                        || !early_considered.insert(index)
                    {
                        continue;
                    }
                    let script = unit.build_script.and_then(|id| outputs[id].script.as_ref());
                    let cfg = unit_cfg(&plan, index, script)?;
                    let source = target_source(
                        &plan,
                        index,
                        script,
                        cfg,
                        None,
                        unit.target.root.clone(),
                        Vec::new(),
                    )?;
                    let work =
                        super::build::EarlyLibrary::new(&source, options, &parent.join("deps"))?;
                    if work.destination().exists()
                        || early_libraries.contains_key(work.destination())
                    {
                        continue;
                    }
                    if early_stage.is_none() {
                        early_stage = Some(super::fetch::Temporary::with_prefix(
                            &parent.join("deps"),
                            "early-target",
                        )?);
                    }
                    let stage = early_stage
                        .as_ref()
                        .expect("early staging directory")
                        .0
                        .join(format!("target-{index}.flib"));
                    early_libraries.insert(work.destination().to_owned(), stage.clone());
                    let sender = finished.clone();
                    std::thread::Builder::new()
                        .stack_size(8 * 1024 * 1024)
                        .spawn_scoped(scope, move || {
                            let mut completion = super::build::JobCompletion {
                                sender,
                                index,
                                result: None,
                            };
                            completion.result =
                                Some(work.compile(&stage, artifacts).and_then(|ok| {
                                    if ok {
                                        Ok(None)
                                    } else {
                                        Err(format!("compilation of {} failed", source.name))
                                    }
                                }));
                        })
                        .map_err(|error| format!("cannot start target library: {error}"))?;
                    running += 1;
                    reservations[index] = 1;
                }
            }
            if failure.is_none()
                && (parallel_hosts || !serial_macro_hosts)
                && target_graph.is_none()
                && running != 0
                && running < jobs
                && let Some(build) = overlap_root
            {
                let waiting = |index: usize| selected[index] && !done[index];
                let pending: BTreeSet<usize> = (0..plan.units.len())
                    .filter(|&index| waiting(index))
                    .collect();
                let script = |index: usize| plan.units[index].target.kind == "build-script";
                let scripts = pending.iter().filter(|&&index| script(index)).count();
                let host = |index: usize| {
                    let name = if script(index) {
                        "build-script"
                    } else {
                        "host"
                    };
                    root.join(unit_name(&plan, index, &version)).join(name)
                };
                if !pending.iter().any(|&index| decides_root(index))
                    && (scripts == 0 || !outputs.iter().any(links))
                    && pending
                        .iter()
                        .any(|&index| matches!(host(index).try_exists(), Ok(false)))
                {
                    // The target graph reads finished outputs. A waiting macro
                    // crate has its host's path, and gets the exports later.
                    let mut inputs = outputs.clone();
                    for &index in pending.iter().filter(|&&index| !script(index)) {
                        inputs[index] = Output {
                            artifact: Some(host(index)),
                            macros: Some(Vec::new()),
                            ..Output::default()
                        };
                    }
                    host_capacity = (scripts + (pending.len() - scripts).min(host_graph_limit))
                        .clamp(running, jobs - 1);
                    let host_jobs = Arc::new(std::sync::atomic::AtomicUsize::new(host_capacity));
                    let (sender, hosts) = std::sync::mpsc::channel();
                    let late = LateHosts {
                        units: pending,
                        hosts,
                        host_jobs: Arc::clone(&host_jobs),
                    };
                    late_hosts = Some((sender, host_jobs));
                    if start.is_some() {
                        let hosts = if scripts == 0 {
                            "macro hosts"
                        } else {
                            "build scripts"
                        };
                        eprintln!("started the target graph beside the {hosts}");
                    }
                    let plan = Arc::clone(&plan);
                    let rustc = version.clone();
                    let root_unit = plan.root_units[0];
                    target_graph = Some(
                        std::thread::Builder::new()
                            .stack_size(8 * 1024 * 1024)
                            .spawn_scoped(outer, move || {
                                let _strategy = crate::builtins::strategy_scope(panic_strategy)?;
                                let prepared = Prepared {
                                    version: 1,
                                    kind: "flux-native-prepared",
                                    rustc,
                                    macro_host_compiler: "flux",
                                    plan: &plan,
                                    outputs: inputs,
                                };
                                compile_root(
                                    &prepared,
                                    root_unit,
                                    build,
                                    jobs,
                                    super::build::Mode::Build(None),
                                    &OnceLock::new(),
                                    &BTreeMap::new(),
                                    Some(late),
                                    None,
                                )
                            })
                            .map_err(|error| format!("cannot start the target graph: {error}"))?,
                    );
                }
            }
            if running == 0 {
                break;
            }
            received = Some(completions.recv().map_err(|e| e.to_string())?);
        }
        failure.or(early_failure).map_or(Ok(()), Err)
    });
    // No host job is left. A macro crate still waiting has a failed host.
    if let Some((hosts, host_jobs)) = late_hosts {
        release_host_jobs(&host_jobs, 0);
        drop(hosts);
    }
    hosts_result?;
    if done.iter().any(|d| !d) {
        return Err("native host units depend on each other in a cycle".into());
    }
    if batch_hosts {
        if !reused_hosts {
            check_hosts::record(&plan, &outputs);
        }
        check_hosts::remember(
            &plan,
            options,
            requested_build,
            &root,
            &selected,
            &host,
            serial_macro_hosts,
        );
    }
    if let Some(started) = host_started {
        eprintln!("{:<38}  {:>10.2?}", "native host jobs", started.elapsed());
    }
    let plan_started = start.map(|_| std::time::Instant::now());
    let prepared = Prepared {
        version: 1,
        kind: "flux-native-prepared",
        rustc: version,
        macro_host_compiler: if native_macros { "flux" } else { "rustc" },
        plan: plan_ref,
        outputs,
    };
    crate::daemon::watch_packages(
        prepared
            .plan
            .packages
            .iter()
            .filter(|package| package.source.is_none())
            .map(|package| package.manifest.as_path()),
        &prepared.plan.lockfile,
    );
    let plan_path =
        (build.is_none() || options.plan.is_some() || !crate::daemon::serving()).then(|| {
            options.plan.clone().unwrap_or_else(|| {
                prepared
                    .plan
                    .workspace_root
                    .join("target/flux/native-prepared-plan.json")
            })
        });
    let publish = |path: &Path| -> Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec_pretty(&prepared).map_err(|e| e.to_string())?;
        if std::fs::read(path).ok().as_deref() != Some(bytes.as_slice()) {
            crate::flib::write_atomic(path, &bytes).map_err(|e| e.to_string())?;
        }
        if let Some(started) = plan_started {
            eprintln!(
                "{:<38}  {:>10.2?}",
                "prepared plan publication",
                started.elapsed()
            );
        }
        Ok(())
    };
    let compile = || match build {
        Some(options) => {
            if let Some(server) = server {
                // The sysroot query can outlast -vV and run alongside host
                // jobs. A failed query is reported only if a macro needs it.
                let result =
                    crate::proc_macro::rustc_server_with(&prepared.rustc, || match server {
                        ServerQuery::Cached(path) => Ok(path),
                        ServerQuery::Pending(query, cache) => {
                            let path = query.join().expect("rustc sysroot worker panicked")?;
                            if let Some(cache) = cache {
                                cache.write(&prepared.rustc, &path);
                            }
                            Ok(path)
                        }
                    });
                let _ = macro_server.set(result);
            }
            if let Some(start) = start {
                eprintln!(
                    "{:<38}  {:>10.2?}",
                    "planning + native host preparation",
                    start.elapsed()
                );
            }
            let graph = target_graph.map(|graph| graph.join().expect("target graph panicked"));
            if outdated_graph {
                if start.is_some() {
                    eprintln!("building again for the native libraries of a build script");
                }
            } else if let Some(status) = graph {
                let status = status?;
                if status != ExitCode::SUCCESS {
                    return Ok(status);
                }
                if let Some(args) = &command_options.run_args {
                    return run_binary(&prepared, options, args);
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(graph) = early_graph
                && let &[root] = prepared.plan.root_units.as_slice()
            {
                return compile_root(
                    &prepared,
                    root,
                    options,
                    jobs,
                    super::build::Mode::Check(Some(graph)),
                    &macro_server,
                    &early_libraries,
                    None,
                    None,
                );
            }
            compile_plan(
                &prepared,
                options,
                jobs,
                command_options,
                &macro_server,
                &early_libraries,
            )
        }
        None => Ok(ExitCode::SUCCESS),
    };
    let Some(path) = plan_path else {
        return compile();
    };
    let report = || {
        eprintln!(
            "prepared native host tools without Cargo: {}",
            path.display()
        );
    };
    if build.is_none() || jobs == 1 {
        publish(&path)?;
        report();
        return compile();
    }
    // Nothing in a build reads the plan file, so it is written beside it.
    report();
    std::thread::scope(|scope| {
        let published = scope.spawn(|| publish(&path));
        let status = compile()?;
        published.join().expect("plan publication panicked")?;
        Ok(status)
    })
}

/// Reports a host that a probe found fresh as [`flux_unit`] reports one that
/// it checked itself.
fn append_checked_host(status: &mut String, plan: &Plan, index: usize, output: &Output) {
    let unit = &plan.units[index];
    let package = &plan.packages[unit.package].name;
    let kind = &unit.target.kind;
    let stem = unit.target.name.replace('-', "_");
    writeln!(
        status,
        "flux host {package} {kind} ({index})\nfresh flux host {stem}"
    )
    .expect("writing to a string");
    if output.script.is_some() {
        writeln!(
            status,
            "{}fresh build script {package}",
            output.pending_warnings
        )
        .expect("writing to a string");
    }
}

/// Reports a host of a batch that kept all of its hosts.
fn append_fresh_host(status: &mut String, plan: &Plan, index: usize, output: &Output) {
    let unit = &plan.units[index];
    status.push_str(&output.pending_warnings);
    writeln!(
        status,
        "fresh {} host {}",
        unit.target.kind, plan.packages[unit.package].name,
    )
    .expect("writing to a string");
}

/// Build scripts and macro hosts that are not done when the target graph
/// starts.
struct LateHosts {
    units: BTreeSet<usize>,
    hosts: std::sync::mpsc::Receiver<(usize, Output)>,
    host_jobs: Arc<std::sync::atomic::AtomicUsize>,
}

/// Gives the target graph the job slots that host jobs no longer use.
fn release_host_jobs(host_jobs: &std::sync::atomic::AtomicUsize, used: usize) {
    host_jobs.fetch_min(used, std::sync::atomic::Ordering::AcqRel);
}

struct HostToolchain<'scope> {
    rustc: OsString,
    version: String,
    server: Option<ServerQuery<'scope>>,
}

enum ServerQuery<'scope> {
    Cached(PathBuf),
    Pending(
        std::thread::ScopedJoinHandle<'scope, Result<PathBuf>>,
        Option<toolchain_cache::QueryCache>,
    ),
}

fn host_rustc_identity<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    requested: &OsStr,
    cache_path: Option<&Path>,
) -> Result<HostToolchain<'scope>> {
    let rustc = resolve_host_rustc(requested)?;
    let cache = cache_path.and_then(|path| toolchain_cache::QueryCache::capture(path, &rustc));
    if let Some((version, server)) = cache.as_ref().and_then(toolchain_cache::QueryCache::read) {
        return Ok(HostToolchain {
            rustc,
            version,
            server: Some(ServerQuery::Cached(server)),
        });
    }
    let server = cache_path.map(|_| {
        let rustc = rustc.clone();
        let pending = scope.spawn(move || {
            crate::flib::time("rustc sysroot query", || {
                crate::proc_macro::query_rustc_server(&rustc)
            })
        });
        ServerQuery::Pending(pending, cache)
    });
    let version = crate::flib::time("rustc version query", || {
        crate::cargo::output(Command::new(&rustc).arg("-vV"), "rustc version")
    })?;
    Ok(HostToolchain {
        rustc,
        version,
        server,
    })
}

#[cfg(unix)]
fn resolve_host_rustc(rustc: &OsStr) -> Result<OsString> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let path = Path::new(rustc);
    let program = if path.file_name() == Some(rustc) {
        let Some(program) = std::env::var_os("PATH").and_then(|dirs| {
            std::env::split_paths(&dirs)
                .map(|dir| dir.join(path))
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        }) else {
            return Ok(rustc.to_owned());
        };
        program
    } else {
        path.to_owned()
    };
    let program = std::path::absolute(program).map_err(|e| e.to_string())?;
    let sibling = program.with_file_name("rustup");
    let rustup = if program
        .metadata()
        .ok()
        .zip(sibling.metadata().ok())
        .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
    {
        Some(sibling)
    } else {
        program
            .canonicalize()
            .ok()
            .filter(|path| path.file_name() == Some(OsStr::new("rustup")))
    };
    // Resolve Rustup's proxy before each worker changes to its package directory.
    // Explicit compiler binaries and wrappers keep their original entry point.
    if let Some(rustup) = rustup {
        let path = crate::cargo::output(
            Command::new(rustup).args(["which", "rustc"]),
            "rustup rustc selection",
        )?;
        return Ok(path.trim_end().into());
    }
    Ok(program.into_os_string())
}

#[cfg(not(unix))]
fn resolve_host_rustc(rustc: &OsStr) -> Result<OsString> {
    Ok(rustc.to_owned())
}

/// Serializes preparations of one workspace, which share its host directory.
fn lock_directory(root: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(root.join(".lock"))
        .map_err(|e| e.to_string())?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            eprintln!(
                "waiting for another native host preparation in {}",
                root.display()
            );
            file.lock().map_err(|e| e.to_string())?;
        }
        Err(error) => return Err(format!("cannot lock native build directory: {error}")),
    }
    Ok(file)
}

type StageDirectory = (PathBuf, crate::flib::executable::Stamp);

/// A settled scan can be reused while its directory entries still match.
fn clean_stages(target: &Path) -> bool {
    static LAST: std::sync::Mutex<Option<(PathBuf, Vec<StageDirectory>)>> =
        std::sync::Mutex::new(None);
    if !crate::daemon::serving() {
        return remove_stale_stages(target).0;
    }
    let mut last = LAST.lock().expect("stage cleanup cache poisoned");
    if last.as_ref().is_some_and(|(path, directories)| {
        path == target
            && directories
                .iter()
                .all(|(path, stamp)| stage_directory_stamp(path) == Some(*stamp))
    }) {
        return false;
    }
    let before = stage_directories(target);
    let (removed, complete) = remove_stale_stages(target);
    *last = before
        .filter(|before| complete && !removed && stage_directories(target).as_ref() == Some(before))
        .map(|directories| (target.to_owned(), directories));
    removed
}

fn stage_directory_stamp(path: &Path) -> Option<crate::flib::executable::Stamp> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let stamp = crate::flib::executable::Stamp::of(&metadata);
    (metadata.is_dir() && stamp.settled()).then_some(stamp)
}

fn stage_directories(target: &Path) -> Option<Vec<StageDirectory>> {
    let mut directories = vec![(target.to_owned(), stage_directory_stamp(target)?)];
    for entry in std::fs::read_dir(target).ok()? {
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        if kind.is_symlink() {
            return None;
        }
        if kind.is_dir() {
            let path = entry.path();
            // The profile stamp also detects the creation of an absent deps directory.
            directories.push((path.clone(), stage_directory_stamp(&path)?));
            let deps = path.join("deps");
            match std::fs::symlink_metadata(&deps) {
                Ok(_) => directories.push((deps.clone(), stage_directory_stamp(&deps)?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    directories.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Some(directories)
}

/// Deletes the staging directories of killed builds. The caller holds the
/// workspace lock, so no running build uses one.
fn remove_stale_stages(target: &Path) -> (bool, bool) {
    let Ok(profiles) = std::fs::read_dir(target) else {
        return (false, false);
    };
    let mut removed = false;
    let mut complete = true;
    for profile in profiles {
        let Ok(profile) = profile else {
            complete = false;
            continue;
        };
        let deps = match std::fs::read_dir(profile.path().join("deps")) {
            Ok(deps) => deps,
            Err(error) => {
                complete &= matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                );
                continue;
            }
        };
        for entry in deps {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".flux-pipeline-") || name.starts_with(".flux-early-target-") {
                removed = true;
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    (removed, complete)
}

/// Units whose outputs `index` reads: its dependencies and build script, and
/// for a build script, the scripts whose `links` metadata it receives.
fn prerequisites(plan: &Plan, index: usize) -> Vec<usize> {
    let unit = &plan.units[index];
    let mut waits: Vec<usize> = unit.dependencies.iter().map(|(_, d)| *d).collect();
    waits.extend(unit.build_script);
    if unit.target.kind == "build-script"
        && let Some(owner) = plan.units.iter().find(|u| {
            u.package == unit.package
                && u.feature_domain == unit.feature_domain
                && u.target.kind != "build-script"
        })
    {
        waits.extend(
            owner
                .dependencies
                .iter()
                .filter_map(|(_, d)| linked_build_script(plan, *d).map(|(_, script)| script)),
        );
    }
    waits
}

/// Build scripts and native macro hosts compile their host libraries from
/// source. Before starting, wait for the outputs those libraries consume.
fn flux_host_prerequisites(plan: &Plan, root: usize, waits: &mut Vec<usize>) {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = plan.units[root]
        .dependencies
        .iter()
        .map(|(_, id)| *id)
        .collect();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let unit = &plan.units[id];
        waits.extend(unit.build_script);
        if unit.target.kind == "proc-macro" {
            waits.push(id);
        } else {
            pending.extend(unit.dependencies.iter().map(|(_, id)| *id));
        }
    }
}

/// A stable directory name for a unit: its identity, not its plan position
/// or the time of the run.
fn unit_name(plan: &Plan, index: usize, rustc: &str) -> String {
    let unit = &plan.units[index];
    let package = &plan.packages[unit.package];
    let identity = serde_json::json!([
        package.name,
        package.version,
        package.source,
        package.manifest,
        unit.domain,
        unit.feature_domain,
        unit.target.kind,
        unit.target.name,
        unit.target.root,
        unit.target.edition,
        unit.features,
        rustc,
    ]);
    let hash = hex(&crate::flib::digest(identity.to_string().as_bytes())[..8]);
    if unit.target.kind == "build-script" {
        format!("build-{}-{hash}", package.name)
    } else {
        format!("{}-{hash}", unit.target.name.replace('-', "_"))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Find scripts that can reuse a library built for another script in this plan.
fn shared_build_scripts(plan: &Plan) -> BTreeSet<usize> {
    let mut first_user = vec![None; plan.units.len()];
    let mut seen = vec![None; plan.units.len()];
    let mut shared = BTreeSet::new();
    let mut pending = Vec::new();
    let mut dependencies = Vec::new();
    for (script, unit) in plan.units.iter().enumerate() {
        if unit.domain != Domain::Host || unit.target.kind != "build-script" {
            continue;
        }
        pending.clear();
        dependencies.clear();
        pending.extend(unit.dependencies.iter().map(|(_, id)| *id));
        while let Some(id) = pending.pop() {
            if seen[id].replace(script) == Some(script) {
                continue;
            }
            // Proc-macro hosts have a separate compilation and loading path.
            if plan.units[id].target.kind == "proc-macro" {
                dependencies.clear();
                break;
            }
            dependencies.push(id);
            pending.extend(plan.units[id].dependencies.iter().map(|(_, dep)| *dep));
        }
        for &id in &dependencies {
            let first = *first_user[id].get_or_insert(script);
            if first != script {
                shared.insert(first);
                shared.insert(script);
            }
        }
    }
    shared
}

/// Settings shared by every host unit that Flux compiles.
struct HostSettings<'a> {
    version: &'a str,
    cfg: &'a str,
    rustc: &'a OsStr,
    native_macros: bool,
    debug_assertions: bool,
    release: bool,
    jobs: usize,
    compile_jobs: usize,
    optimize_scripts: bool,
    timings: bool,
    shared_dependencies: bool,
    artifacts: &'a FreshArtifacts,
    link_inputs: &'a crate::host_cache::LinkInputs,
}

/// The invocation parameters of a script in an unchanged host plan.
struct PreparedScript {
    sources: Vec<SourceInput>,
    native: flux_codegen::NativeLink,
    command: Command,
    cache: OnceLock<crate::host_cache::HostCache>,
}

enum HostJob<'a> {
    Build,
    Probe,
    ProbeScript(&'a PreparedScript),
    ProbeMacro(&'a crate::proc_macro_native::MacroHost),
}

impl PreparedScript {
    fn new(
        plan: &Plan,
        outputs: &[Output],
        index: usize,
        root: &Path,
        host: &HostSettings<'_>,
    ) -> Result<Self> {
        let directory = root.join(unit_name(plan, index, host.version));
        let (sources, native) = host_sources(plan, outputs, index, host.version)?;
        let command = script_command(plan, outputs, index, &directory, host)?;
        Ok(Self {
            sources,
            native,
            command,
            cache: OnceLock::new(),
        })
    }
}

/// Compiles and runs a build script, or builds a Flux macro host. A probe
/// checks the existing outputs without executing the job.
fn flux_unit(
    plan: &Plan,
    outputs: &[Output],
    index: usize,
    root: &Path,
    host: &HostSettings<'_>,
    job: HostJob<'_>,
) -> Result<Option<Output>> {
    let fresh_only = !matches!(job, HostJob::Build);
    let prepared = match job {
        HostJob::ProbeScript(prepared) => Some(prepared),
        HostJob::Build | HostJob::Probe | HostJob::ProbeMacro(_) => None,
    };
    let HostSettings {
        version,
        debug_assertions,
        compile_jobs,
        optimize_scripts,
        timings,
        shared_dependencies,
        artifacts,
        link_inputs,
        ..
    } = *host;
    let unit = &plan.units[index];
    let package = &plan.packages[unit.package];
    let directory = root.join(unit_name(plan, index, version));
    if !fresh_only {
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    }
    let stem = unit.target.name.replace('-', "_");
    let mut output = Output::default();
    let compile_started = (timings && !fresh_only).then(std::time::Instant::now);
    if unit.target.kind != "build-script" {
        output.macros = if let HostJob::ProbeMacro(prepared) = job {
            prepared.probe(link_inputs)?
        } else {
            let (sources, native) = host_sources(plan, outputs, index, version)?;
            if !fresh_only {
                eprintln!("flux host {} proc-macro ({index})", package.name);
            }
            crate::proc_macro_native::build_host_graph(
                sources,
                &directory,
                native,
                Some(link_inputs),
                fresh_only,
            )?
        };
        if output.macros.is_none() {
            return if fresh_only {
                Ok(None)
            } else {
                Err("cannot compile procedural macro host with flux".into())
            };
        }
        output.artifact = Some(directory.join("host"));
        if let Some(started) = compile_started {
            eprintln!(
                "macro host {} compile: {:.2?}",
                package.name,
                started.elapsed()
            );
        }
        return Ok(Some(output));
    }
    let artifact = directory.join("build-script");
    let inputs;
    let (sources, native): (&[SourceInput], _) = if let Some(prepared) = prepared {
        (&prepared.sources, prepared.native.clone())
    } else {
        inputs = host_sources(plan, outputs, index, version)?;
        (&inputs.0, inputs.1)
    };
    if !fresh_only {
        eprintln!("flux host {} build-script ({index})", package.name);
    }
    let options = crate::BuildOptions {
        panic_strategy: flux_syntax::PanicStrategy::Abort,
        optimize: false,
        fast_build: false,
        optimize_build_script: optimize_scripts,
        timings,
        debug_assertions: Some(debug_assertions),
        codegen_units: None,
        lto: false,
        strip: None,
        jit: crate::build::host_images(&native),
    };
    let compiled = if shared_dependencies && native == flux_codegen::NativeLink::default() {
        if fresh_only {
            return Ok(None);
        }
        link_inputs.clear();
        super::build::run_script(
            sources,
            &artifact,
            &root.join("flux-deps"),
            artifacts,
            options,
            compile_jobs,
            &native,
        )? == ExitCode::SUCCESS
    } else {
        crate::build::compile_cached(
            CompileRequest {
                file: &unit.target.root,
                crate_name: &stem,
                output: &artifact,
                sources,
                native,
                options,
                jit: None,
            },
            link_inputs,
            fresh_only,
            prepared.map(|prepared| &prepared.cache),
        )?
    };
    if !compiled {
        if fresh_only {
            return Ok(None);
        }
        return Err(format!(
            "cannot compile build script for {} with flux",
            package.name
        ));
    }
    if let Some(started) = compile_started {
        eprintln!(
            "build script {} compile: {:.2?}",
            package.name,
            started.elapsed()
        );
    }
    let out = directory.join("out");
    if !fresh_only {
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    }
    let mut command = prepared
        .is_none()
        .then(|| script_command(plan, outputs, index, &directory, host))
        .transpose()?;
    let run = prepared
        .map(|prepared| &prepared.command)
        .or(command.as_ref())
        .expect("script has a command");
    let cache = script_cache::RunCache::new(&directory, &out);
    if let Some(stdout) = cache.fresh_stdout(run, !fresh_only)
        && let Ok((script, _)) = parse_script(
            &stdout,
            out.clone(),
            fresh_only.then_some(&mut output.pending_warnings),
        )
    {
        if !fresh_only {
            eprintln!("fresh build script {}", package.name);
        }
        output.script = Some(script);
        output.artifact = Some(artifact);
        return Ok(Some(output));
    }
    if fresh_only {
        return Ok(None);
    }
    cache.invalidate().map_err(|e| e.to_string())?;
    link_inputs.clear();
    let started = std::time::SystemTime::now();
    let run_started = timings.then(std::time::Instant::now);
    let command = command.as_mut().expect("only a build can run a script");
    let result = start_command(command)
        .output()
        .map_err(|e| format!("cannot run build script for {}: {e}", package.name))?;
    if let Some(started) = run_started {
        eprintln!(
            "build script {} run: {:.2?}",
            package.name,
            started.elapsed()
        );
    }
    crate::flib::write_atomic(&directory.join("stdout"), &result.stdout)
        .map_err(|e| e.to_string())?;
    crate::flib::write_atomic(&directory.join("stderr"), &result.stderr)
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "build script for {} failed: {}\n{}\n{}",
            package.name,
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    let text = String::from_utf8(result.stdout)
        .map_err(|e| format!("invalid build-script output: {e}"))?;
    let (script, rerun) = parse_script(&text, out.clone(), None)?;
    cache.record(command, &rerun, &text, started);
    output.script = Some(script);
    output.artifact = Some(artifact);
    Ok(Some(output))
}

/// Starts the program of `command`, which may be a JIT image. `command` itself
/// keeps naming the program, whose contents a record of the run covers.
fn start_command(command: &Command) -> Command {
    let mut start = flux_codegen::jit::command(Path::new(command.get_program()));
    start.args(command.get_args());
    if let Some(directory) = command.get_current_dir() {
        start.current_dir(directory);
    }
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => start.env(name, value),
            None => start.env_remove(name),
        };
    }
    start
}

fn script_command(
    plan: &Plan,
    outputs: &[Output],
    index: usize,
    directory: &Path,
    host: &HostSettings<'_>,
) -> Result<Command> {
    let HostSettings {
        cfg,
        rustc,
        native_macros,
        release,
        jobs,
        ..
    } = *host;
    let unit = &plan.units[index];
    let package = &plan.packages[unit.package];
    let built = unit.build_script.and_then(|id| outputs[id].script.as_ref());
    let env = unit_environment(plan, index, built)?;
    let mut run = Command::new(directory.join("build-script"));
    clean_environment(&mut run);
    run.current_dir(package.manifest.parent().ok_or("manifest has no parent")?)
        .envs(&env)
        .env("OUT_DIR", directory.join("out"))
        .env("HOST", &plan.host)
        .env("TARGET", &plan.target)
        .env("OPT_LEVEL", if release { "3" } else { "0" })
        .env("DEBUG", if release { "false" } else { "true" })
        .env("PROFILE", if release { "release" } else { "debug" })
        .env("NUM_JOBS", jobs.to_string())
        .env(
            "RUSTC",
            if native_macros {
                std::env::current_exe()
                    .map_err(|e| e.to_string())?
                    .into_os_string()
            } else {
                rustc.to_owned()
            },
        )
        .env(
            "RUSTDOC",
            std::env::var_os("RUSTDOC")
                .unwrap_or_else(|| Path::new(rustc).with_file_name("rustdoc").into()),
        )
        .env(
            "CARGO_ENCODED_RUSTFLAGS",
            plan.configuration.rustflags.join("\x1f"),
        )
        .env("CARGO_CFG_FEATURE", unit.features.join(","));
    if native_macros {
        run.env("FLUX_COMPILER_PROBE", "1");
    }
    if let Some(links) = &package.links {
        run.env("CARGO_MANIFEST_LINKS", links);
    }
    for feature in &unit.features {
        run.env(format!("CARGO_FEATURE_{}", env_name(feature)?), "1");
    }
    for (name, value) in cfg_environment(cfg)? {
        run.env(name, value);
    }
    for (name, value) in dependency_metadata(plan, index, outputs)? {
        run.env(name, value);
    }
    Ok(run)
}

/// Profile settings for rustc-compiled host libraries and procedural macros.
struct RustcHostProfile {
    opt_level: String,
    debug_assertions: bool,
    overflow_checks: bool,
}

impl RustcHostProfile {
    fn read(profile: &crate::cargo::Profile) -> Result<Self> {
        let name = profile.name;
        let env_prefix = format!("CARGO_PROFILE_{}", name.to_ascii_uppercase());
        let profile = profile.settings.as_ref();
        let overrides = profile.and_then(|profile| profile.get("build-override"));
        let env_setting = |prefix: &str, key: &str| {
            let env = format!("{prefix}_{}", key.replace('-', "_").to_ascii_uppercase());
            std::env::var_os(&env)
                .map(|value| {
                    value
                        .into_string()
                        .map_err(|_| format!("{env} must be Unicode"))
                })
                .transpose()
        };
        let env_override = |key: &str| env_setting(&format!("{env_prefix}_BUILD_OVERRIDE"), key);
        let opt_level = match (
            env_override("opt-level")?,
            overrides.and_then(|o| o.get("opt-level")),
        ) {
            (Some(value), _) => value,
            (None, None) => "0".into(),
            (None, Some(toml::Value::Integer(value))) => value.to_string(),
            (None, Some(toml::Value::String(value))) => value.clone(),
            _ => return Err(format!("invalid profile.{name}.build-override.opt-level")),
        };
        if !matches!(opt_level.as_str(), "0" | "1" | "2" | "3" | "s" | "z") {
            return Err(format!(
                "invalid profile.{name}.build-override.opt-level: {opt_level}"
            ));
        }
        // Unlike the optimization level, these settings inherit from the
        // parent profile. A rustc optimization flag alone also changes its
        // implicit assertion and overflow settings.
        let checks = |key: &str| {
            let error = || format!("invalid host profile {name} {key}");
            for (env, value) in [
                (env_override(key)?, overrides.and_then(|o| o.get(key))),
                (
                    env_setting(&env_prefix, key)?,
                    profile.and_then(|p| p.get(key)),
                ),
            ] {
                if let Some(env) = env {
                    return env.parse().map_err(|_| error());
                }
                if let Some(value) = value {
                    return value.as_bool().ok_or_else(error);
                }
            }
            Ok(name == "dev")
        };
        Ok(Self {
            opt_level,
            debug_assertions: checks("debug-assertions")?,
            overflow_checks: checks("overflow-checks")?,
        })
    }

    fn apply(&self, command: &mut Command) {
        let optimized = self.opt_level != "0";
        if optimized {
            command.arg(format!("-Copt-level={}", self.opt_level));
        }
        if self.debug_assertions == optimized {
            command.arg(format!("-Cdebug-assertions={}", self.debug_assertions));
        }
        if self.overflow_checks != self.debug_assertions {
            command.arg(format!("-Coverflow-checks={}", self.overflow_checks));
        }
    }
}

/// A rustc compilation of one host library or proc macro, ready for a worker.
struct RustcUnit {
    command: Command,
    label: String,
    artifact: PathBuf,
    dep_info: PathBuf,
    fingerprint: PathBuf,
    key: String,
}

fn rustc_unit(
    plan: &Plan,
    outputs: &[Output],
    index: usize,
    root: &Path,
    rustc: &OsStr,
    version: &str,
    profile: &RustcHostProfile,
) -> Result<RustcUnit> {
    let unit = &plan.units[index];
    let package = &plan.packages[unit.package];
    let name = unit_name(plan, index, version);
    let directory = root.join(&name);
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let metadata = name.rsplit_once('-').map_or("", |(_, hash)| hash);
    let stem = unit.target.name.replace('-', "_");
    let deps = root.join("deps");
    let proc_macro = unit.target.kind == "proc-macro";
    let artifact = if proc_macro {
        deps.join(format!(
            "lib{stem}-{metadata}.{}",
            std::env::consts::DLL_EXTENSION
        ))
    } else {
        deps.join(format!("lib{stem}-{metadata}.rlib"))
    };
    let dep_info = directory.join("dep-info.d");
    let built = unit.build_script.and_then(|id| outputs[id].script.as_ref());
    let env = unit_environment(plan, index, built)?;
    let mut command = Command::new(rustc);
    clean_environment(&mut command);
    command
        .current_dir(package.manifest.parent().ok_or("manifest has no parent")?)
        .envs(&env)
        .arg(&unit.target.root)
        .arg(format!("--edition={}", unit.target.edition))
        .args([
            "--crate-name",
            &stem,
            "--crate-type",
            if proc_macro { "proc-macro" } else { "rlib" },
        ])
        .arg(format!("-Cmetadata={metadata}"))
        // Rustc also writes intermediate object files, even when link and
        // dep-info below have explicit paths. Keep those out of the package
        // directory, which concurrent workspace builds may share.
        .arg("--out-dir")
        .arg(&directory)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg(format!(
            "--emit=dep-info={},link={}",
            dep_info.display(),
            artifact.display()
        ));
    if package.source.is_some() {
        command.args(["--cap-lints", "allow"]);
    }
    profile.apply(&mut command);
    if proc_macro {
        command.args(["--extern", "proc_macro"]);
    }
    for feature in &unit.features {
        command.arg("--cfg").arg(format!("feature={feature:?}"));
    }
    for cfg in &plan.configuration.cfgs {
        command.arg("--cfg").arg(cfg);
    }
    if let Some(built) = built {
        for cfg in &built.cfgs {
            command.arg("--cfg").arg(cfg);
        }
        for cfg in &built.check_cfgs {
            command.arg("--check-cfg").arg(cfg);
        }
        for (flag, value) in &built.linker {
            command.arg(flag).arg(value);
        }
    }
    // Inputs: the compiler, the exact command and the dependencies' own
    // fingerprints, which change whenever a dependency is rebuilt.
    // Variables the command only removes are left out: which of them exist
    // depends on the caller's environment, and dep-info records any read.
    let mut key = format!(
        "{version}\n{:?}\n{:?}\n",
        command.get_program(),
        command.get_current_dir()
    );
    for arg in command.get_args() {
        key.push_str(&format!("{arg:?}\n"));
    }
    for (name, value) in command.get_envs() {
        if let Some(value) = value {
            key.push_str(&format!("{name:?}={value:?}\n"));
        }
    }
    if let Some(built) = built {
        key.push_str(&native_libraries(
            built,
            package.manifest.parent().ok_or("manifest has no parent")?,
        ));
    }
    for (alias, dependency) in &unit.dependencies {
        let path = outputs[*dependency]
            .artifact
            .as_ref()
            .ok_or("missing compiled host dependency")?;
        command
            .arg("--extern")
            .arg(format!("{alias}={}", path.display()));
        let fingerprint = std::fs::read(fingerprint_path(path)).unwrap_or_default();
        key.push_str(&format!(
            "{alias}={} {}\n",
            path.display(),
            hex(&crate::flib::digest(&fingerprint))
        ));
    }
    Ok(RustcUnit {
        command,
        label: format!("{} {} ({index})", package.name, unit.target.kind),
        fingerprint: fingerprint_path(&artifact),
        artifact,
        dep_info,
        key: hex(&crate::flib::digest(key.as_bytes())),
    })
}

/// Describes every native library in a build script's search directories.
/// Rustc's dep-info leaves them out, and `#[link]` can name any of them.
fn native_libraries(script: &ScriptOutput, package: &Path) -> String {
    let mut libraries = BTreeSet::new();
    for (flag, value) in &script.linker {
        let path = match value.split_once('=') {
            Some(("native" | "all", path)) => path,
            Some(("crate" | "dependency" | "framework", _)) => continue,
            _ => value,
        };
        if flag != "-L" {
            continue;
        }
        for entry in std::fs::read_dir(package.join(path))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let library = path.extension().is_some_and(|extension| {
                ["a", "dylib", "so", "tbd", "lib"]
                    .iter()
                    .any(|library| extension == *library)
            });
            if library && let Ok(metadata) = path.metadata() {
                let modified = metadata.modified().ok();
                libraries.insert(format!("{path:?} {} {modified:?}\n", metadata.len()));
            }
        }
    }
    libraries.into_iter().collect()
}

/// Recorded beside the artifact, so that dependents can find it.
fn fingerprint_path(artifact: &Path) -> PathBuf {
    artifact.with_extension("fingerprint")
}

/// What a fresh rustc artifact was built from: the command's key, the
/// output artifact's digest, and every source file and environment variable
/// rustc's dep-info reported reading.
#[derive(Serialize, serde::Deserialize, PartialEq, Eq)]
struct Fingerprint {
    key: String,
    artifact: String,
    files: Vec<(PathBuf, String)>,
    env: Vec<(String, Option<String>)>,
}

impl RustcUnit {
    fn run(mut self, proc_macro: bool) -> Result<Output> {
        if self.fresh() {
            eprintln!("fresh host {}", self.label);
        } else {
            // A failed or interrupted build must not look fresh afterwards.
            let _ = std::fs::remove_file(&self.fingerprint);
            eprintln!("rustc host {}", self.label);
            let started = std::time::SystemTime::now();
            crate::cargo::output(&mut self.command, "native host compilation")?;
            let fingerprint = self.record(started)?;
            let bytes = serde_json::to_vec(&fingerprint).map_err(|e| e.to_string())?;
            crate::flib::write_atomic(&self.fingerprint, &bytes).map_err(|e| e.to_string())?;
        }
        Ok(Output {
            artifact: Some(self.artifact),
            rustc_command: proc_macro.then(|| Arc::new(self.command)),
            ..Output::default()
        })
    }

    fn fresh(&self) -> bool {
        let Ok(bytes) = std::fs::read(&self.fingerprint) else {
            return false;
        };
        let Ok(recorded) = serde_json::from_slice::<Fingerprint>(&bytes) else {
            return false;
        };
        recorded.key == self.key
            && std::fs::read(&self.artifact)
                .is_ok_and(|b| blake3::hash(&b).to_hex().as_str() == recorded.artifact)
            && recorded.files.iter().all(|(path, hash)| {
                std::fs::read(path).is_ok_and(|b| hex(&crate::flib::digest(&b)) == *hash)
            })
            && recorded
                .env
                .iter()
                .all(|(name, value)| self.env_value(name) == *value)
    }

    /// The value rustc sees for `name`: set or removed by the command, or inherited.
    fn env_value(&self, name: &str) -> Option<String> {
        match self.command.get_envs().find(|(key, _)| *key == name) {
            Some((_, value)) => value.map(|v| v.to_string_lossy().into_owned()),
            None => std::env::var(name).ok(),
        }
    }

    fn record(&self, started: std::time::SystemTime) -> Result<Fingerprint> {
        let text = std::fs::read_to_string(&self.dep_info).map_err(|e| e.to_string())?;
        let artifact_bytes = std::fs::read(&self.artifact).map_err(|e| e.to_string())?;
        let directory = self.command.get_current_dir().unwrap_or(Path::new("."));
        let mut fingerprint = Fingerprint {
            key: self.key.clone(),
            artifact: blake3::hash(&artifact_bytes).to_hex().to_string(),
            files: Vec::new(),
            env: Vec::new(),
        };
        for line in text.lines() {
            if let Some(variable) = line.strip_prefix("# env-dep:") {
                let (name, value) = match variable.split_once('=') {
                    Some((name, value)) => (name, Some(unescape_env(value))),
                    None => (variable, None),
                };
                fingerprint.env.push((name.to_owned(), value));
            } else if let Some(path) = line.strip_suffix(':')
                && !path.is_empty()
                && !path.starts_with('#')
            {
                // Empty make rules name each input file once.
                let path = directory.join(unescape_make_path(path));
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let metadata = path.metadata().map_err(|e| e.to_string())?;
                let hash = if Stamp::of(&metadata).changed_before(started) {
                    hex(&crate::flib::digest(&bytes))
                } else {
                    // Rustc may have read an earlier version. This matches no
                    // later content, and differs from build to build so that
                    // dependents are rebuilt too.
                    format!("changed during the build at {started:?}")
                };
                fingerprint.files.push((path, hash));
            }
        }
        Ok(fingerprint)
    }
}

fn unescape_make_path(raw: &str) -> String {
    let mut path = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some(escaped @ (' ' | '#' | '$' | ':' | '\\'))) => {
                path.push(escaped);
                chars.next();
            }
            ('$', Some('$')) => {
                path.push('$');
                chars.next();
            }
            _ => path.push(c),
        }
    }
    path
}

fn unescape_env(value: &str) -> String {
    let mut text = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some('n')) => {
                text.push('\n');
                chars.next();
            }
            ('\\', Some('\\')) => {
                text.push('\\');
                chars.next();
            }
            _ => text.push(c),
        }
    }
    text
}

// Only libraries consumed by a rustc ABI proc-macro host need rustc artifacts.
fn rustc_dependencies(plan: &Plan, id: usize, needed: &mut BTreeSet<usize>) {
    if !needed.insert(id) {
        return;
    }
    for (_, dependency) in &plan.units[id].dependencies {
        rustc_dependencies(plan, *dependency, needed);
    }
}

/// The source graph of a host unit, and the native libraries its
/// dependencies' build scripts request.
fn host_sources(
    plan: &Plan,
    outputs: &[Output],
    root: usize,
    rustc: &str,
) -> Result<(Vec<SourceInput>, flux_codegen::NativeLink)> {
    #[allow(clippy::too_many_arguments)]
    fn visit(
        plan: &Plan,
        outputs: &[Output],
        id: usize,
        rustc: &str,
        root: usize,
        indices: &mut BTreeMap<usize, usize>,
        sources: &mut Vec<SourceInput>,
        native: &mut flux_codegen::NativeLink,
    ) -> Result<usize> {
        if let Some(index) = indices.get(&id) {
            return Ok(*index);
        }
        let unit = &plan.units[id];
        let script = unit.build_script.and_then(|i| outputs[i].script.as_ref());
        let mut cfg = unit_cfg(plan, id, script)?;
        let environment = unit_environment(plan, id, script)?;
        // A dependency proc macro runs in its own host, outside this link.
        if let Some(script) = script
            && (unit.target.kind != "proc-macro" || id == root)
        {
            link_directives(plan, id, script, native)?;
        }
        let macros = if unit.target.kind == "proc-macro" && id != root {
            cfg.names.push(flux_intern::Symbol::intern("proc_macro"));
            Some(macro_exports(
                rustc,
                &outputs[id],
                &unit.target,
                cfg.clone(),
                None,
            )?)
        } else {
            None
        };
        let mut dependencies = Vec::new();
        if macros.is_none() {
            for (alias, dependency) in &unit.dependencies {
                dependencies.push((
                    alias.clone(),
                    visit(
                        plan,
                        outputs,
                        *dependency,
                        rustc,
                        root,
                        indices,
                        sources,
                        native,
                    )?,
                ));
            }
        }
        let index = sources.len();
        indices.insert(id, index);
        sources.push(SourceInput {
            compilation_dir: Some(plan.workspace_root.clone()),
            package_identity: None,
            host_macros: macros,
            file: unit.target.root.clone(),
            name: unit.target.name.replace('-', "_"),
            edition: crate::cargo::edition(&unit.target.edition)?,
            dependencies,
            cfg,
            environment: Some(environment),
            immutable_source: plan.packages[unit.package].source.is_some(),
        });
        Ok(index)
    }
    let mut sources = Vec::new();
    let mut native = flux_codegen::NativeLink::default();
    visit(
        plan,
        outputs,
        root,
        rustc,
        root,
        &mut BTreeMap::new(),
        &mut sources,
        &mut native,
    )?;
    Ok((sources, native))
}

/// Adds the `-l` and `-L` requests of `unit`'s build script to `native`.
/// Like Cargo, every library's requests reach each link that includes it.
fn link_directives(
    plan: &Plan,
    unit: usize,
    script: &ScriptOutput,
    native: &mut flux_codegen::NativeLink,
) -> Result<()> {
    let directory = package_directory(plan, unit)?;
    for (flag, value) in &script.linker {
        if flag == "-l" {
            crate::cargo::link_library(native, value)?;
        } else {
            crate::cargo::link_search(native, value, directory);
        }
    }
    Ok(())
}

fn package_directory(plan: &Plan, unit: usize) -> Result<&Path> {
    let manifest = &plan.packages[plan.units[unit].package].manifest;
    Ok(manifest.parent().ok_or("manifest has no parent")?)
}

fn macro_exports(
    rustc: &str,
    output: &Output,
    target: &Target,
    cfg: flux_hir::CrateCfg,
    server: Option<&Path>,
) -> Result<Vec<flux_hir::ProcMacro>> {
    if let Some(exports) = &output.macros {
        return Ok(exports.clone());
    }
    let artifact = output.artifact.as_ref().ok_or("missing host macro")?;
    let discovered;
    let server = if let Some(server) = server {
        server
    } else {
        discovered = crate::proc_macro::rustc_server(rustc)?;
        &discovered
    };
    let edition = crate::cargo::edition(&target.edition)?;
    let mut exports = crate::proc_macro::exports_from_server(
        server,
        artifact,
        &target.root,
        edition,
        cfg,
        Some(&artifact.with_extension("macro-exports-v1")),
    )?;
    // An exported macro can be declared by a macro in a host dependency.
    // Expand under the same edition, features, profile and externs as the dylib.
    if exports.iter().any(|export| export.helpers.is_none())
        && let Some(command) = &output.rustc_command
    {
        let expanded = expand_host_crate(command)?;
        let declarations =
            flux_hir::expanded_proc_macro_declarations(expanded.into_boxed_str(), edition)?;
        for export in &mut exports {
            if export.helpers.is_none()
                && let Some(helpers) = declarations.get(export.name.as_str())
            {
                export.helpers = Some(
                    helpers
                        .iter()
                        .map(|name| flux_intern::Symbol::intern(name))
                        .collect(),
                );
            }
        }
    }
    Ok(exports)
}

fn expand_host_crate(compilation: &Command) -> Result<String> {
    let mut command = Command::new(compilation.get_program());
    if let Some(directory) = compilation.get_current_dir() {
        command.current_dir(directory);
    }
    for (name, value) in compilation.get_envs() {
        if let Some(value) = value {
            command.env(name, value);
        } else {
            command.env_remove(name);
        }
    }
    command.args(
        compilation
            .get_args()
            .filter(|arg| !arg.as_encoded_bytes().starts_with(b"--emit=")),
    );
    command
        .env("RUSTC_BOOTSTRAP", "1")
        .arg("-Zunpretty=expanded");
    crate::cargo::output(&mut command, "rustc host macro declaration expansion")
}

/// The variables that `unit` and its build script see, with those its build
/// script sets.
fn unit_environment(
    plan: &Plan,
    unit: usize,
    script: Option<&ScriptOutput>,
) -> Result<BTreeMap<String, String>> {
    let unit = &plan.units[unit];
    let mut env = plan.configuration.environment.clone();
    env.extend(environment(&plan.packages[unit.package], &unit.target)?);
    if let Some(script) = script {
        env.extend(script.environment.clone());
        env.insert(
            "OUT_DIR".into(),
            script.out_dir.to_string_lossy().into_owned(),
        );
    }
    Ok(env)
}

fn unit_cfg(plan: &Plan, unit: usize, script: Option<&ScriptOutput>) -> Result<flux_hir::CrateCfg> {
    let mut cfgs = plan.configuration.cfgs.clone();
    cfgs.extend(script.into_iter().flat_map(|script| script.cfgs.clone()));
    crate::cargo::cfg(&cfgs, &plan.units[unit].features)
}

/// The configuration of a procedural macro crate that a target crate imports.
fn macro_cfg(
    plan: &Plan,
    unit: usize,
    script: Option<&ScriptOutput>,
) -> Result<flux_hir::CrateCfg> {
    let mut cfg = unit_cfg(plan, unit, script)?;
    cfg.names.push(flux_intern::Symbol::intern("proc_macro"));
    Ok(cfg)
}

fn environment(package: &PlannedPackage, target: &Target) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::from([
        (
            "CARGO_MANIFEST_DIR".into(),
            package
                .manifest
                .parent()
                .ok_or("manifest has no parent")?
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "CARGO_MANIFEST_PATH".into(),
            package.manifest.to_string_lossy().into_owned(),
        ),
        ("CARGO_PKG_NAME".into(), package.name.clone()),
        ("CARGO_PKG_VERSION".into(), package.version.clone()),
        ("CARGO_CRATE_NAME".into(), target.name.replace('-', "_")),
    ]);
    let version = semver::Version::parse(&package.version).map_err(|e| e.to_string())?;
    for (key, value) in [
        ("MAJOR", version.major.to_string()),
        ("MINOR", version.minor.to_string()),
        ("PATCH", version.patch.to_string()),
        ("PRE", version.pre.to_string()),
    ] {
        env.insert(format!("CARGO_PKG_VERSION_{key}"), value);
    }
    for (key, field) in [
        ("DESCRIPTION", "description"),
        ("HOMEPAGE", "homepage"),
        ("REPOSITORY", "repository"),
        ("LICENSE", "license"),
        ("LICENSE_FILE", "license-file"),
        ("RUST_VERSION", "rust-version"),
    ] {
        env.insert(
            format!("CARGO_PKG_{key}"),
            package
                .fields
                .get(field)
                .and_then(toml::Value::as_str)
                .unwrap_or("")
                .into(),
        );
    }
    env.insert(
        "CARGO_PKG_AUTHORS".into(),
        super::strings(package.fields.get("authors"))?.join(":"),
    );
    if matches!(target.kind.as_str(), "bin" | "test-bin") {
        env.insert("CARGO_BIN_NAME".into(), target.name.clone());
    }
    Ok(env)
}
/// Gives a tool the caller's environment as Cargo would, without the package
/// variables of an enclosing build.
fn clean_environment(command: &mut Command) {
    if let Some(driver) = crate::cargo::inherited_environment().get("CARGO") {
        command.env("CARGO", driver);
    }
    for (key, _) in std::env::vars_os() {
        if crate::cargo::sets_variable(&key.to_string_lossy()) {
            command.env_remove(key);
        }
    }
}
fn env_name(name: &str) -> Result<String> {
    if !name.is_ascii() {
        return Err("non-ascii build-script environment names are not supported yet".into());
    }
    Ok(name
        .chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect())
}
fn cfg_environment(cfg: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::<String, Vec<String>>::new();
    for line in cfg.lines() {
        let (key, value) = if let Some((key, value)) = line.split_once('=') {
            (
                key,
                serde_json::from_str::<String>(value).map_err(|e| e.to_string())?,
            )
        } else {
            (line, String::new())
        };
        values
            .entry(format!("CARGO_CFG_{}", env_name(key)?))
            .or_default()
            .push(value);
    }
    Ok(values.into_iter().map(|(k, v)| (k, v.join(","))).collect())
}
fn dependency_metadata(
    plan: &Plan,
    script: usize,
    outputs: &[Output],
) -> Result<BTreeMap<String, String>> {
    let unit = &plan.units[script];
    // A build script receives links metadata from normal dependencies of its package,
    // not from the libraries used to compile the build script itself.
    let owner = plan
        .units
        .iter()
        .find(|u| {
            u.package == unit.package
                && u.feature_domain == unit.feature_domain
                && u.target.kind != "build-script"
        })
        .ok_or("build script has no owning package unit")?;
    let mut env = BTreeMap::new();
    for (links, script) in owner
        .dependencies
        .iter()
        .filter_map(|(_, d)| linked_build_script(plan, *d))
    {
        let output = outputs
            .get(script)
            .and_then(|o| o.script.as_ref())
            .ok_or("dependency metadata is not ready")?;
        for (key, value) in &output.metadata {
            env.insert(
                format!("DEP_{}_{}", env_name(links)?, env_name(key)?),
                value.clone(),
            );
        }
    }
    Ok(env)
}
fn linked_build_script(plan: &Plan, dependency: usize) -> Option<(&str, usize)> {
    let unit = &plan.units[dependency];
    Some((
        plan.packages[unit.package].links.as_deref()?,
        unit.build_script?,
    ))
}

fn parse_script(
    text: &str,
    out_dir: PathBuf,
    mut pending_warnings: Option<&mut String>,
) -> Result<(ScriptOutput, script_cache::Rerun)> {
    let mut output = ScriptOutput {
        out_dir,
        ..Default::default()
    };
    let mut rerun = script_cache::Rerun::default();
    for line in text.lines() {
        let line = line.trim();
        let (instruction, modern) = if let Some(s) = line.strip_prefix("cargo::") {
            (s, true)
        } else if let Some(s) = line.strip_prefix("cargo:") {
            (s, false)
        } else {
            continue;
        };
        let (key, value) = instruction
            .split_once('=')
            .ok_or_else(|| format!("invalid build-script directive: {line}"))?;
        match key {
            "rerun-if-changed" => {
                rerun.paths.insert(value.into());
            }
            "rerun-if-env-changed" => {
                rerun.environment.insert(value.into());
            }
            "rustc-cfg" => {
                crate::cargo::cfg(&[value.into()], &[])?;
                output.cfgs.push(value.into());
            }
            "rustc-check-cfg" => output.check_cfgs.push(value.into()),
            "rustc-env" => {
                let (key, value) = value
                    .split_once('=')
                    .ok_or("expected rustc-env=NAME=VALUE")?;
                output.environment.insert(key.into(), value.into());
            }
            "rustc-link-lib" => output.linker.push(("-l".into(), value.into())),
            "rustc-link-arg" | "rustc-link-arg-bins" | "rustc-link-arg-bin" => {
                output
                    .link_args
                    .extend(crate::cargo::binary_link_arg(key, value)?);
            }
            // Flux builds only binaries.
            "rustc-link-arg-tests"
            | "rustc-link-arg-examples"
            | "rustc-link-arg-benches"
            | "rustc-link-arg-cdylib"
            | "rustc-cdylib-link-arg" => {}
            "rustc-link-search" => output.linker.push(("-L".into(), value.into())),
            "rustc-flags" => {
                let mut flags = value.split_whitespace();
                while let Some(flag) = flags.next() {
                    if matches!(flag, "-l" | "-L") {
                        output.linker.push((
                            flag.into(),
                            flags.next().ok_or("missing rustc-flags argument")?.into(),
                        ));
                    } else if flag.starts_with("-l") || flag.starts_with("-L") {
                        output.linker.push((flag[..2].into(), flag[2..].into()));
                    } else {
                        return Err(format!("unsupported build-script rustc flag {flag}"));
                    }
                }
            }
            "metadata" if modern => {
                let (key, value) = value.split_once('=').ok_or("expected metadata=KEY=VALUE")?;
                output.metadata.insert(key.into(), value.into());
            }
            "warning" => match pending_warnings.as_deref_mut() {
                Some(buffer) => {
                    writeln!(buffer, "build script warning: {value}").expect("writing to a string")
                }
                None => eprintln!("build script warning: {value}"),
            },
            "error" => return Err(format!("build script error: {value}")),
            _ if key.starts_with("rustc-") || modern => {
                return Err(format!("unsupported build-script directive {key}"));
            }
            _ => {
                output.metadata.insert(key.into(), value.into());
            }
        }
    }
    Ok((output, rerun))
}

fn compile_plan(
    prepared: &Prepared<'_>,
    options: crate::BuildOptions,
    jobs: usize,
    cli: &super::Options,
    macro_server: &OnceLock<Result<PathBuf>>,
    early_libraries: &BTreeMap<PathBuf, PathBuf>,
) -> Result<ExitCode> {
    let plan = prepared.plan;
    let kind = |root: usize| plan.units[root].target.kind.as_str();
    // Packages of a workspace can have targets of one name, and then their
    // executables share a path.
    let path = |root: usize| (kind(root), plan.units[root].target.name.as_str());
    // As in Cargo, the first test runs when every executable is built, and
    // documentation tests run last.
    let mut roots = plan.root_units.clone();
    roots.sort_by_key(|&root| kind(root) == "doctest");
    let mut roots = roots.as_slice();
    // The libraries that the executables so far have built. Those of a library
    // target have another form, and so have those of an executable that links
    // native libraries.
    let mut built = BTreeSet::new();
    let libraries = |root: usize| {
        let mut needed = needed_units(plan, root);
        let script = |id: usize| {
            let script = plan.units[id].build_script?;
            prepared.outputs[script].script.as_ref()
        };
        let links = (needed.iter().filter_map(|&id| script(id)))
            .any(|script| !script.linker.is_empty())
            || script(root).is_some_and(|script| {
                !script_link_arguments(script, &plan.units[root].target.name).is_empty()
            });
        needed.remove(&root);
        needed.into_iter().map(move |id| (links, id))
    };
    let executable = |root: usize| matches!(kind(root), "bin" | "test" | "test-lib" | "test-bin");
    let mut tests: Vec<usize> = Vec::new();
    let mut failed = false;
    while let Some(&root) = roots.first() {
        if kind(root) == "doctest" || tests.iter().any(|&test| path(test) == path(root)) {
            failed |= run_tests(prepared, options, cli, std::mem::take(&mut tests))?;
        }
        let mut beside = 1;
        let libraries_built = libraries(root).all(|library| built.contains(&library));
        if jobs > 1 && !crate::daemon::serving() {
            let mut paths: BTreeSet<_> = tests.iter().map(|&test| path(test)).collect();
            // Optimized executables share their compiled units, so the others
            // can compile beside the first one, once it has built the
            // libraries. Without optimization the first one also compiles
            // the instances that the others link.
            let mut available = built.clone();
            if executable(root) && options.release() && !cli.check_mode {
                available.extend(libraries(root));
            }
            let mut ready = |root: usize| {
                executable(root)
                    && libraries(root).all(|library| available.contains(&library))
                    && paths.insert(path(root))
            };
            beside = (roots.iter().take_while(|&&root| ready(root)).count()).max(1);
        }
        let (now, later) = roots.split_at(beside);
        roots = later;
        let status = if now.len() > 1 {
            compile_roots(
                prepared,
                now,
                libraries_built,
                options,
                jobs,
                cli.check_mode,
                macro_server,
                early_libraries,
            )?
        } else {
            compile_one_root(
                prepared,
                root,
                options,
                jobs,
                cli,
                macro_server,
                early_libraries,
            )?
        };
        if executable(root) {
            built.extend(libraries(root));
        }
        if status != ExitCode::SUCCESS {
            return Ok(status);
        }
        if cli.test_mode && !cli.check_mode && !cli.test_no_run {
            tests.extend(now.iter().filter(|&&root| kind(root).starts_with("test")));
        }
    }
    failed |= run_tests(prepared, options, cli, tests)?;
    if let Some(args) = &cli.run_args {
        return run_binary(prepared, options, args);
    }
    Ok(if failed {
        ExitCode::from(101)
    } else {
        ExitCode::SUCCESS
    })
}

/// Compiles one root with the whole job budget.
fn compile_one_root(
    prepared: &Prepared<'_>,
    root: usize,
    options: crate::BuildOptions,
    jobs: usize,
    cli: &super::Options,
    macro_server: &OnceLock<Result<PathBuf>>,
    early_libraries: &BTreeMap<PathBuf, PathBuf>,
) -> Result<ExitCode> {
    std::thread::scope(|scope| {
        let mode = if cli.check_mode {
            // Native macro catalogs are already prepared. The remaining
            // target inputs can be assembled while the graph is checked.
            let graph = if !cli.test_mode
                && prepared.macro_host_compiler == "flux"
                && prepared.plan.root_units.len() == 1
            {
                super::build::check_graph::prefetch(scope, jobs)
            } else {
                None
            };
            super::build::Mode::Check(graph)
        } else {
            let target = &prepared.plan.units[root].target;
            let graph = if !cli.test_mode
                && prepared.macro_host_compiler == "flux"
                && early_libraries.is_empty()
                && prepared.plan.root_units.len() == 1
                && target.kind == "bin"
            {
                super::build::preflight::prefetch(
                    scope,
                    &output_directory(prepared.plan, options).join(&target.name),
                    jobs,
                )
            } else {
                None
            };
            super::build::Mode::Build(graph)
        };
        compile_root(
            prepared,
            root,
            options,
            jobs,
            mode,
            macro_server,
            early_libraries,
            None,
            None,
        )
    })
}

/// Whether the libraries of several executables are built. The executable that
/// builds them opens the gate, and the others wait at it.
#[derive(Default)]
struct Libraries {
    built: std::sync::Mutex<Option<bool>>,
    changed: std::sync::Condvar,
}

impl Libraries {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<bool>> {
        (self.built.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Lets the others start, or go home if there is nothing to start from.
    /// Only the first call counts.
    fn finish(&self, built: bool) {
        self.lock().get_or_insert(built);
        self.changed.notify_all();
    }

    fn wait(&self) -> bool {
        (self.changed)
            .wait_while(self.lock(), |built| built.is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .expect("waited for the libraries")
    }
}

/// Compiles or checks executables beside each other. Their libraries are all
/// built, or the first one builds them with every job slot and the others
/// start when it is done with that. Much of the work on one program runs on
/// one thread, so each gets a share of the job slots and borrows what the
/// others leave idle.
#[allow(clippy::too_many_arguments)]
fn compile_roots(
    prepared: &Prepared<'_>,
    roots: &[usize],
    libraries_built: bool,
    options: crate::BuildOptions,
    jobs: usize,
    check: bool,
    macro_server: &OnceLock<Result<PathBuf>>,
    early_libraries: &BTreeMap<PathBuf, PathBuf>,
) -> Result<ExitCode> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let builders = roots.len().min(jobs.div_ceil(3));
    let _pool = crate::backend_workers::open_pool(jobs);
    let _instances = (!check).then(flux_codegen::share_instances);
    let next = AtomicUsize::new(0);
    let statuses = std::sync::Mutex::new(BTreeMap::new());
    let strategy = crate::builtins::selected_strategy();
    let share = (jobs / builders).max(1);
    let libraries = Libraries::default();
    if libraries_built {
        libraries.finish(true);
    }
    let beside = super::build::Beside {
        libraries_built: &|| libraries.finish(true),
        jobs: share,
    };
    let build = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&root) = roots.get(index) else {
                break;
            };
            let builds_libraries = index == 0 && !libraries_built;
            if !builds_libraries && !libraries.wait() {
                break;
            }
            // Also when its build panics, the others do not wait for ever.
            struct Failed<'a>(&'a Libraries);
            impl Drop for Failed<'_> {
                fn drop(&mut self) {
                    self.0.finish(false);
                }
            }
            let failed = builds_libraries.then(|| Failed(&libraries));
            let status = crate::builtins::strategy_scope(strategy).and_then(|_strategy| {
                compile_root(
                    prepared,
                    root,
                    options,
                    if builds_libraries { jobs } else { share },
                    if check {
                        super::build::Mode::Check(None)
                    } else {
                        super::build::Mode::Build(None)
                    },
                    macro_server,
                    early_libraries,
                    None,
                    builds_libraries.then_some(&beside),
                )
            });
            if status
                .as_ref()
                .is_ok_and(|status| *status == ExitCode::SUCCESS)
            {
                // It also finishes without a start when nothing changed.
                libraries.finish(true);
            } else {
                // Later roots do not start. Those that compile now finish.
                next.store(roots.len(), Ordering::Relaxed);
            }
            drop(failed);
            (statuses.lock().expect("root status lock poisoned")).insert(root, status);
        }
    };
    std::thread::scope(|scope| -> Result<()> {
        for _ in 0..builders {
            std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, build)
                .map_err(|error| format!("cannot start an executable's build: {error}"))?;
        }
        Ok(())
    })?;
    let mut statuses = statuses.into_inner().expect("root status lock poisoned");
    // Report the first failure in the order of the roots.
    for root in roots {
        let status = statuses.remove(root).unwrap_or(Ok(ExitCode::SUCCESS))?;
        if status != ExitCode::SUCCESS {
            return Ok(status);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs test executables in turn. Returns whether one failed.
fn run_tests(
    prepared: &Prepared<'_>,
    options: crate::BuildOptions,
    cli: &super::Options,
    tests: Vec<usize>,
) -> Result<bool> {
    let plan = prepared.plan;
    let mut failed = false;
    for root in tests {
        let unit = &plan.units[root];
        let directory = output_directory(plan, options);
        let script = unit
            .build_script
            .and_then(|id| prepared.outputs[id].script.as_ref());
        let output = directory.join(format!("{}-{}", unit.target.kind, unit.target.name));
        let mut command = Command::new(output);
        clean_environment(&mut command);
        command
            .args(&cli.test_args)
            .envs(unit_environment(plan, root, script)?)
            .envs(binary_paths(plan, root, &directory))
            .current_dir(package_directory(plan, root)?);
        if crate::daemon::defer(&command, Some(101)) {
            continue;
        }
        let status = command.status().map_err(|e| e.to_string())?;
        failed |= !status.success();
    }
    Ok(failed)
}

/// The link arguments that a package's build script gives its target `name`.
fn script_link_arguments(script: &ScriptOutput, name: &str) -> Vec<String> {
    (script.link_args.iter())
        .filter(|(target, _)| target.as_ref().is_none_or(|target| target == name))
        .map(|(_, argument)| argument.clone())
        .collect()
}

/// `root` and every unit that it needs, directly or not.
fn needed_units(plan: &Plan, root: usize) -> BTreeSet<usize> {
    let mut needed = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if needed.insert(id) {
            pending.extend(prerequisites(plan, id));
        }
    }
    needed
}

/// Runs the one binary `flux run` built, in the current directory.
fn run_binary(
    prepared: &Prepared<'_>,
    options: crate::BuildOptions,
    args: &[String],
) -> Result<ExitCode> {
    let plan = prepared.plan;
    let binaries: Vec<usize> = (plan.root_units.iter().copied())
        .filter(|&root| plan.units[root].target.kind == "bin")
        .collect();
    let &[root] = binaries.as_slice() else {
        let names: Vec<_> = binaries
            .iter()
            .map(|&id| plan.units[id].target.name.as_str())
            .collect();
        return Err(if names.is_empty() {
            "no binary to run".into()
        } else {
            format!("choose a binary with --bin: {}", names.join(", "))
        });
    };
    let unit = &plan.units[root];
    let script = unit
        .build_script
        .and_then(|id| prepared.outputs[id].script.as_ref());
    let mut command = Command::new(output_directory(plan, options).join(&unit.target.name));
    clean_environment(&mut command);
    command
        .args(args)
        .envs(unit_environment(plan, root, script)?);
    if crate::daemon::defer(&command, None) {
        return Ok(ExitCode::SUCCESS);
    }
    let status = command.status().map_err(|e| e.to_string())?;
    Ok(ExitCode::from(crate::build::exit_code(status)))
}

fn output_directory(plan: &Plan, options: crate::BuildOptions) -> PathBuf {
    plan.workspace_root
        .join("target/flux")
        .join(options.profile_name())
}

/// Integration tests find the binaries of their package in `CARGO_BIN_EXE_*`.
fn binary_paths(plan: &Plan, test: usize, directory: &Path) -> BTreeMap<String, String> {
    let test = &plan.units[test];
    plan.units
        .iter()
        .filter(|unit| test.target.kind == "test" && unit.package == test.package)
        .filter(|unit| unit.target.kind == "bin")
        .map(|unit| {
            let path = directory.join(&unit.target.name);
            (
                format!("CARGO_BIN_EXE_{}", unit.target.name),
                path.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

type MacroCatalog = (flux_hir::CrateCfg, Vec<flux_hir::ProcMacro>);

fn target_macro_catalog(
    prepared: &Prepared<'_>,
    id: usize,
    macro_server: &OnceLock<Result<PathBuf>>,
) -> Result<MacroCatalog> {
    let unit = &prepared.plan.units[id];
    let script = unit
        .build_script
        .and_then(|id| prepared.outputs[id].script.as_ref());
    let cfg = macro_cfg(prepared.plan, id, script)?;
    let output = &prepared.outputs[id];
    let server = if output.macros.is_none() {
        Some(
            macro_server
                .get_or_init(|| crate::proc_macro::rustc_server(&prepared.rustc))
                .as_ref()
                .map_err(Clone::clone)?
                .as_path(),
        )
    } else {
        None
    };
    let exports = macro_exports(&prepared.rustc, output, &unit.target, cfg.clone(), server)?;
    Ok((cfg, exports))
}

fn prepare_macro_catalogs(
    prepared: &Prepared<'_>,
    units: &[usize],
    jobs: usize,
    macro_server: &OnceLock<Result<PathBuf>>,
) -> BTreeMap<usize, Result<MacroCatalog>> {
    if jobs < 2 || units.len() < 2 {
        return BTreeMap::new();
    }
    let prepare = |batch: &[usize]| -> Vec<_> {
        batch
            .iter()
            .map(|&id| (id, target_macro_catalog(prepared, id, macro_server)))
            .collect()
    };
    std::thread::scope(|scope| {
        let mut batches = units.chunks(units.len().div_ceil(jobs));
        let first = batches.next().expect("macro catalog work");
        let mut workers = Vec::new();
        let mut catalogs = BTreeMap::new();
        for batch in batches {
            match std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || prepare(batch))
            {
                Ok(worker) => workers.push(worker),
                Err(_) => catalogs.extend(prepare(batch)),
            }
        }
        catalogs.extend(prepare(first));
        for worker in workers {
            catalogs.extend(worker.join().expect("macro catalog worker panicked"));
        }
        catalogs
    })
}

fn target_source(
    plan: &Plan,
    id: usize,
    script: Option<&ScriptOutput>,
    cfg: flux_hir::CrateCfg,
    macros: Option<Vec<flux_hir::ProcMacro>>,
    file: PathBuf,
    dependencies: Vec<(String, usize)>,
) -> Result<SourceInput> {
    let unit = &plan.units[id];
    Ok(SourceInput {
        compilation_dir: Some(plan.workspace_root.clone()),
        package_identity: None,
        host_macros: macros,
        file,
        name: unit.target.name.replace('-', "_"),
        edition: crate::cargo::edition(&unit.target.edition)?,
        dependencies,
        cfg,
        environment: Some(unit_environment(plan, id, script)?),
        immutable_source: plan.packages[unit.package].source.is_some(),
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_root(
    prepared: &Prepared<'_>,
    root_unit: usize,
    options: crate::BuildOptions,
    jobs: usize,
    mode: super::build::Mode<'_>,
    macro_server: &OnceLock<Result<PathBuf>>,
    early_libraries: &BTreeMap<PathBuf, PathBuf>,
    late_hosts: Option<LateHosts>,
    beside: Option<&super::build::Beside<'_>>,
) -> Result<ExitCode> {
    let plan = prepared.plan;
    if plan.units[root_unit].target.kind == "proc-macro" {
        return Ok(ExitCode::SUCCESS);
    }
    let needed = needed_units(plan, root_unit);
    let target_imports: BTreeSet<_> = plan
        .units
        .iter()
        .filter(|unit| unit.domain == Domain::Target)
        .flat_map(|unit| unit.dependencies.iter().map(|(_, id)| *id))
        .filter(|&id| plan.units[id].target.kind == "proc-macro")
        .collect();
    let macros: Vec<_> = needed
        .iter()
        .copied()
        .filter(|&id| {
            plan.units[id].target.kind == "proc-macro"
                && (plan.units[id].domain == Domain::Target || target_imports.contains(&id))
                && prepared.outputs[id].macros.is_none()
        })
        .collect();
    let mut catalogs = prepare_macro_catalogs(prepared, &macros, jobs, macro_server);
    let mut sources = Vec::<SourceInput>::new();
    let mut indices = BTreeMap::<usize, usize>::new();
    let mut native = flux_codegen::NativeLink::default();
    let mut doc_dependencies = None;
    for (id, unit) in plan.units.iter().enumerate() {
        if !needed.contains(&id) {
            continue;
        }
        if unit.target.kind == "build-script"
            || (unit.domain == Domain::Host && unit.target.kind != "proc-macro")
        {
            continue;
        }
        // Only proc macros imported by target units need a Flux host catalog.
        if unit.domain == Domain::Host && !target_imports.contains(&id) {
            continue;
        }
        let script = unit
            .build_script
            .and_then(|i| prepared.outputs[i].script.as_ref());
        let (cfg, macros) = if unit.target.kind == "proc-macro" {
            let (cfg, exports) = catalogs
                .remove(&id)
                .unwrap_or_else(|| target_macro_catalog(prepared, id, macro_server))?;
            (cfg, Some(exports))
        } else {
            (unit_cfg(plan, id, script)?, None)
        };
        if macros.is_none()
            && let Some(script) = script
        {
            link_directives(plan, id, script, &mut native)?;
        }
        let mut dependencies = if macros.is_some() {
            Vec::new()
        } else {
            unit.dependencies
                .iter()
                .map(|(alias, id)| {
                    indices
                        .get(id)
                        .copied()
                        .map(|index| (alias.clone(), index))
                        .ok_or("missing target dependency".to_owned())
                })
                .collect::<Result<Vec<_>>>()?
        };
        // Tests of a procedural macro crate read its source as an ordinary crate.
        let macro_source =
            unit.target.proc_macro && matches!(unit.target.kind.as_str(), "test-lib" | "doctest");
        if unit.target.kind == "doctest" {
            doc_dependencies = Some(dependencies.clone());
            if !macro_source {
                continue;
            }
            dependencies.retain(|(_, index)| sources[*index].name != unit.target.name);
        }
        let file = if macros.is_some() {
            prepared.outputs[id]
                .artifact
                .clone()
                .ok_or("missing host macro")?
        } else {
            unit.target.root.clone()
        };
        if macro_source {
            dependencies.push(("proc_macro".into(), sources.len()));
            sources.push(crate::proc_macro_native::runtime(
                &plan.workspace_root.join("target/flux/native-host"),
            )?);
        }
        indices.insert(id, sources.len());
        sources.push(target_source(
            plan,
            id,
            script,
            cfg,
            macros,
            file,
            dependencies,
        )?);
        if macro_source {
            let source = sources.last_mut().expect("pushed source");
            let proc_macro = flux_intern::Symbol::intern("proc_macro");
            source.cfg.names.push(proc_macro);
        }
    }
    if let Some(dependencies) = doc_dependencies {
        let binary = &plan.units[root_unit];
        let root = sources
            .iter()
            .position(|source| source.file == binary.target.root)
            .ok_or("missing doctest library")?;
        let output =
            output_directory(plan, options).join(format!("lib{}.flib", sources[root].name));
        std::fs::create_dir_all(output.parent().ok_or("doctest output has no parent")?)
            .map_err(|e| e.to_string())?;
        let status = super::build::run(&sources, root, &output, options, jobs, true, &native)?;
        if status != ExitCode::SUCCESS {
            return Ok(status);
        }
        // A dependency error must never satisfy an example's compile_fail flag.
        // Check every direct doctest dependency before interpreting examples.
        for (alias, index) in &dependencies {
            if *index == root {
                continue;
            }
            let checked = output.with_file_name(format!("lib{alias}-doctest-dependency.flib"));
            let status =
                super::build::run(&sources, *index, &checked, options, jobs, true, &native)?;
            if status != ExitCode::SUCCESS {
                return Ok(status);
            }
        }
        return crate::doctest::run(
            &sources,
            root,
            &dependencies,
            &output,
            options,
            jobs,
            &native,
        );
    }
    let root = *indices.get(&root_unit).ok_or("missing root unit")?;
    // Link arguments apply to the package's own binaries only.
    let binary = &plan.units[root_unit];
    let test = binary.target.kind.starts_with("test");
    if test {
        let source = &mut sources[root];
        source.cfg.names.push(flux_intern::Symbol::intern("test"));
        if binary.target.harness {
            let harness = flux_intern::Symbol::intern("__flux_test_harness");
            source.cfg.names.push(harness);
        }
        let paths = binary_paths(plan, root_unit, &output_directory(plan, options));
        source.environment.get_or_insert_default().extend(paths);
    }
    let library = !matches!(
        binary.target.kind.as_str(),
        "bin" | "test" | "test-lib" | "test-bin"
    );
    if let Some(script) = (binary.build_script).and_then(|i| prepared.outputs[i].script.as_ref()) {
        let arguments = script_link_arguments(script, &binary.target.name);
        crate::cargo::link_arguments(&mut native, &arguments, package_directory(plan, root_unit)?)?;
    }
    let name = if library {
        format!("lib{}.flib", binary.target.name.replace('-', "_"))
    } else if test {
        format!("{}-{}", binary.target.kind, binary.target.name)
    } else {
        binary.target.name.clone()
    };
    let directory = output_directory(plan, options);
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let graph = match mode {
        super::build::Mode::Build(graph) => graph,
        super::build::Mode::Check(graph) => {
            // Libraries are checked into `deps`. An executable's record lies
            // beside the build's output and never replaces it. Integration tests
            // check the package's binaries too, with unwinding.
            let strategy = options.panic_strategy.as_str();
            let output = super::build::checked_output(&directory.join(name), strategy)
                .ok_or("invalid check output path")?;
            return super::build::check(
                &sources,
                root,
                &output,
                options,
                jobs,
                super::build::CheckTarget { library, graph },
                &native,
            );
        }
    };
    let output = directory.join(name);
    let late = late_hosts.map(|late| {
        // The hosts that each source still waits for. A macro crate with a
        // build script waits for both.
        let mut waiting = BTreeMap::<usize, (usize, SourceInput, BTreeSet<usize>)>::new();
        for (&unit, &source) in &indices {
            let planned = &plan.units[unit];
            let macro_host = (planned.target.kind == "proc-macro").then_some(unit);
            let hosts: BTreeSet<usize> = (planned.build_script.into_iter())
                .chain(macro_host)
                .filter(|host| late.units.contains(host))
                .collect();
            if !hosts.is_empty() {
                waiting.insert(source, (unit, sources[source].clone(), hosts));
            }
        }
        super::build::LateSources {
            waiting: waiting.keys().copied().collect(),
            hosts: Box::new(late.hosts.into_iter().map(move |(host, output)| {
                for (unit, source, hosts) in waiting.values_mut() {
                    if hosts.remove(&host) {
                        complete_source(plan, *unit, source, &output)?;
                    }
                }
                let completed = waiting.extract_if(.., |_, (_, _, hosts)| hosts.is_empty());
                Ok(completed
                    .map(|(index, (_, source, _))| (index, source))
                    .collect())
            })),
            host_jobs: late.host_jobs,
        }
    });
    super::build::run_with_early_libraries(
        &sources,
        root,
        &output,
        options,
        jobs,
        library,
        &native,
        early_libraries,
        graph,
        late,
        beside,
    )
}

/// Adds what a host job produced to the source of a crate that waited for it.
fn complete_source(
    plan: &Plan,
    unit: usize,
    source: &mut SourceInput,
    output: &Output,
) -> Result<()> {
    if let Some(script) = &output.script {
        source.cfg = if plan.units[unit].target.kind == "proc-macro" {
            macro_cfg(plan, unit, Some(script))?
        } else {
            unit_cfg(plan, unit, Some(script))?
        };
        source.environment = Some(unit_environment(plan, unit, Some(script))?);
    } else {
        source.host_macros = Some(output.macros.clone().ok_or("missing host macro")?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_dep_info_path_unescaping_handles_make_escapes() {
        assert_eq!(
            unescape_make_path(r"a\ b/c\#d/e\$f/g\:h/i\\j"),
            "a b/c#d/e$f/g:h/i\\j"
        );
        assert_eq!(unescape_make_path("dir/$$var/file.rs"), "dir/$var/file.rs");
        // An escaped backslash followed by a space stays a backslash plus space.
        assert_eq!(unescape_make_path(r"a\\ b"), "a\\ b");
    }

    #[test]
    fn rustc_unit_fresh_detects_corrupted_artifact_content() {
        let dir =
            super::super::fetch::Temporary::with_prefix(&std::env::temp_dir(), "rustc-fresh-test")
                .unwrap();
        let src = dir.0.join("lib.rs");
        let artifact = dir.0.join("libdemo.rlib");
        let dep_info = dir.0.join("dep-info.d");
        let fingerprint = fingerprint_path(&artifact);
        std::fs::write(&src, b"pub fn x() {}").unwrap();
        std::fs::write(&artifact, b"valid-rlib-payload").unwrap();
        std::fs::write(&dep_info, format!("{}:\n", src.display())).unwrap();
        let mut command = Command::new("rustc");
        command.current_dir(&dir.0);
        let unit = RustcUnit {
            command,
            label: "demo".into(),
            artifact: artifact.clone(),
            dep_info,
            fingerprint: fingerprint.clone(),
            key: "unit-key".into(),
        };
        // Record with a timestamp far enough in the future so the source file looks settled.
        let started = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let recorded = unit.record(started).unwrap();
        crate::flib::write_atomic(&fingerprint, &serde_json::to_vec(&recorded).unwrap()).unwrap();
        assert!(unit.fresh(), "unmodified artifact must be fresh");

        // Same-size corruption of the artifact must invalidate freshness.
        std::fs::write(&artifact, b"CORRUPTED!-payload").unwrap();
        assert!(!unit.fresh(), "corrupted artifact must not be fresh");
    }
}
