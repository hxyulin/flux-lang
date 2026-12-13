//! Validates prepared native host jobs in one read-only batch.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{Scope, ScopedJoinHandle};

use super::{
    HostJob, HostSettings, Options, Output, Plan, PreparedScript, flux_unit, host_sources,
    unit_name,
};
use crate::host_cache::LinkInputs;
use crate::proc_macro_native::MacroHost;
use crate::{BuildOptions, flib::semantic::FreshArtifacts};

struct CheckedHosts {
    plan: Arc<Plan>,
    outputs: Vec<Output>,
}

static LAST: Mutex<Option<Arc<CheckedHosts>>> = Mutex::new(None);

struct Template {
    plan: Weak<Plan>,
    options: Options,
    build: Option<BuildOptions>,
    selected: Vec<bool>,
    root: PathBuf,
    jobs: usize,
    cfg: String,
    debug_assertions: bool,
    release: bool,
    serial: bool,
    hosts: Weak<CheckedHosts>,
    prepared: BTreeMap<usize, Prepared>,
}

enum Prepared {
    Script(PreparedScript),
    Macro(MacroHost),
}

impl Prepared {
    fn new(
        previous: &CheckedHosts,
        index: usize,
        root: &Path,
        host: &HostSettings<'_>,
    ) -> Result<Self, String> {
        let plan = &previous.plan;
        if plan.units[index].target.kind == "build-script" {
            PreparedScript::new(plan, &previous.outputs, index, root, host).map(Self::Script)
        } else {
            let directory = root.join(unit_name(plan, index, host.version));
            let (sources, native) = host_sources(plan, &previous.outputs, index, host.version)?;
            MacroHost::prepare(sources, &directory, native, true).map(Self::Macro)
        }
    }

    fn probe(&self) -> HostJob<'_> {
        match self {
            Self::Script(script) => HostJob::ProbeScript(script),
            Self::Macro(host) => HostJob::ProbeMacro(host),
        }
    }
}

static CHECK_TEMPLATE: Mutex<Option<Arc<Template>>> = Mutex::new(None);
static BUILD_TEMPLATE: Mutex<Option<Arc<Template>>> = Mutex::new(None);

fn template_slot(options: &Options) -> &Mutex<Option<Arc<Template>>> {
    if options.check_mode {
        &CHECK_TEMPLATE
    } else {
        &BUILD_TEMPLATE
    }
}

pub(in crate::cargo::native) struct Prefetched {
    pub(super) plan: Arc<Plan>,
    pub(super) root: PathBuf,
    pub(super) lock: std::fs::File,
    pub(super) outputs: Vec<Output>,
    pub(super) jobs: usize,
}

/// Validates the previous preparation while the planner checks its inputs.
/// The accepted result must still refer to the same plan and locked root.
pub(in crate::cargo::native) fn prefetch<'scope>(
    scope: &'scope Scope<'scope, '_>,
    plan: &Arc<Plan>,
    options: &Options,
    build: Option<BuildOptions>,
) -> Option<ScopedJoinHandle<'scope, Option<Prefetched>>> {
    let template = template_slot(options)
        .lock()
        .expect("host template poisoned")
        .clone()?;
    if template.options != *options
        || template.build != build
        || !template.plan.ptr_eq(&Arc::downgrade(plan))
    {
        return None;
    }
    let plan = plan.clone();
    Some(scope.spawn(move || {
        let root = &template.root;
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .open(root.join(".lock"))
            .ok()?;
        lock.try_lock().ok()?;
        let artifacts = FreshArtifacts::for_outputs(root);
        let mut link_inputs = LinkInputs::new(template.serial);
        if cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && let Some(sdk) = crate::host_cache::discover_sdk_for_probe()
        {
            link_inputs.set_sdk(sdk);
        }
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let jobs = template.jobs - super::super::PLAN_JOBS_WITH_HOSTS;
        let outputs = link_inputs.probe_batch(jobs, |link_inputs, workers| {
            let host = HostSettings {
                version: "",
                cfg: &template.cfg,
                rustc: &rustc,
                native_macros: true,
                debug_assertions: template.debug_assertions,
                release: template.release,
                jobs: template.jobs,
                compile_jobs: 1,
                optimize_scripts: template.options.optimize_build_scripts,
                timings: false,
                shared_dependencies: false,
                artifacts: &artifacts,
                link_inputs,
            };
            reuse_batch(
                &plan,
                &template.selected,
                root,
                &host,
                workers,
                Some(&template),
            )
        })?;
        Some(Prefetched {
            plan,
            root: root.clone(),
            lock,
            outputs,
            jobs: template.jobs,
        })
    }))
}

pub(super) fn remember(
    plan: &Arc<Plan>,
    options: &Options,
    build: Option<BuildOptions>,
    root: &Path,
    selected: &[bool],
    host: &HostSettings<'_>,
    serial: bool,
) {
    if host.jobs < 8 || std::env::var_os("FLUX_EXPERIMENT_WARM_PLAN").is_none() {
        return;
    }
    let plan = Arc::downgrade(plan);
    let previous = LAST.lock().expect("check host cache poisoned").clone();
    let hosts = previous.as_ref().map(Arc::downgrade).unwrap_or_default();
    let mut slot = template_slot(options)
        .lock()
        .expect("host template poisoned");
    if slot.as_ref().is_some_and(|old| {
        old.plan.ptr_eq(&plan)
            && old.options == *options
            && old.build == build
            && old.root == root
            && old.jobs == host.jobs
            && old.hosts.ptr_eq(&hosts)
    }) {
        return;
    }
    // Substitute prepared invocations only while the host batch they were
    // built from is still the one being validated. Freshness checks continue
    // to validate the sources, linked inputs, and actual script outputs.
    let prepared = previous
        .as_ref()
        .filter(|previous| plan.ptr_eq(&Arc::downgrade(&previous.plan)))
        .into_iter()
        .flat_map(|previous| {
            selected
                .iter()
                .enumerate()
                .filter_map(|(index, &selected)| {
                    selected
                        .then(|| Prepared::new(previous, index, root, host).ok())
                        .flatten()
                        .map(|script| (index, script))
                })
        })
        .collect();
    *slot = Some(Arc::new(Template {
        plan,
        options: options.clone(),
        build,
        selected: selected.to_vec(),
        root: root.to_owned(),
        jobs: host.jobs,
        cfg: host.cfg.to_owned(),
        debug_assertions: host.debug_assertions,
        release: host.release,
        serial,
        hosts,
        prepared,
    }));
}

pub(super) fn enabled(check: bool) -> bool {
    let flag = if check {
        "FLUX_EXPERIMENT_BATCH_CHECK_HOSTS"
    } else {
        "FLUX_EXPERIMENT_BATCH_BUILD_HOSTS"
    };
    crate::daemon::serving() && std::env::var_os(flag).is_some()
}

pub(super) fn reuse(
    plan: &Arc<Plan>,
    selected: &[bool],
    root: &Path,
    host: &HostSettings<'_>,
    workers: usize,
) -> Option<Vec<Output>> {
    reuse_batch(plan, selected, root, host, workers, None)
}

fn reuse_batch(
    plan: &Arc<Plan>,
    selected: &[bool],
    root: &Path,
    host: &HostSettings<'_>,
    workers: usize,
    template: Option<&Template>,
) -> Option<Vec<Output>> {
    let previous = LAST
        .lock()
        .expect("check host cache poisoned")
        .as_ref()
        .filter(|previous| Arc::ptr_eq(&previous.plan, plan))
        .cloned()?;
    let prepared = template
        .filter(|template| template.hosts.ptr_eq(&Arc::downgrade(&previous)))
        .map(|template| &template.prepared);
    let mut jobs: Vec<_> = selected
        .iter()
        .enumerate()
        .filter_map(|(index, &selected)| selected.then_some(index))
        .collect();
    let workers = workers.min(jobs.len()).max(1);
    // Macro hosts often share large source graphs. Distribute those probes
    // across workers before taking the smaller script probes from the queue.
    jobs.sort_by_key(|&index| plan.units[index].target.kind != "proc-macro");
    let next = std::sync::atomic::AtomicUsize::new(0);
    let probe = || {
        std::iter::from_fn(|| jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
            .map(|&index| {
                let job = prepared
                    .and_then(|jobs| jobs.get(&index))
                    .map_or(HostJob::Probe, Prepared::probe);
                let current = flux_unit(plan, &previous.outputs, index, root, host, job)
                    .ok()
                    .flatten()?;
                let old = &previous.outputs[index];
                // Each probe used the previous script outputs for its
                // inputs. They must still equal the current outputs of all
                // supplying jobs before the batch can be accepted.
                (current.script == old.script && current.artifact == old.artifact)
                    .then_some((index, current))
            })
            .collect::<Option<Vec<_>>>()
    };
    let mut outputs = vec![Output::default(); selected.len()];
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers).map(|_| scope.spawn(probe)).collect();
        for result in std::iter::once(probe()).chain(
            helpers
                .into_iter()
                .map(|helper| helper.join().expect("host check worker panicked")),
        ) {
            for (index, output) in result? {
                outputs[index] = output;
            }
        }
        Some(outputs)
    })
}

pub(super) fn record(plan: &Arc<Plan>, outputs: &[Output]) {
    // Host jobs with procedural macro dependencies use the ordinary order.
    // Store scripts alone and create fresh macro catalogs on the next probe.
    let outputs = outputs
        .iter()
        .map(|output| Output {
            artifact: output.artifact.clone(),
            script: output.script.clone(),
            ..Output::default()
        })
        .collect();
    let old = LAST
        .lock()
        .expect("check host cache poisoned")
        .replace(Arc::new(CheckedHosts {
            plan: plan.clone(),
            outputs,
        }));
    drop(old);
}
