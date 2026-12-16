//! Retains one checked graph's freshness proof across daemon requests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread::{Scope, ScopedJoinHandle};

use crate::flib::freshness::Snapshot;
use crate::flib::semantic::CheckedArtifacts;
use crate::flib_build::AddedFunction;

use super::Request;

pub(super) struct Graph {
    payload: [u8; 32],
    edited: usize,
    requests: BTreeMap<usize, Request>,
    artifacts: CheckedArtifacts,
    absent_name: Mutex<Option<String>>,
    addition: Mutex<Option<AdditionProof>>,
    pub(super) libraries: Mutex<Option<super::addition::LibraryGraph>>,
}

#[derive(Clone)]
pub(super) struct AdditionProof {
    pub added: AddedFunction,
    pub producer_sources: Snapshot,
    pub executable_sources: Snapshot,
}

static LAST: Mutex<Option<Arc<Graph>>> = Mutex::new(None);

pub(in crate::cargo::native) struct Probe<'scope> {
    graph: Arc<Graph>,
    inputs: ScopedJoinHandle<'scope, bool>,
}

impl Probe<'_> {
    pub(super) fn matches(
        &self,
        payload: [u8; 32],
        edited: usize,
        requests: &BTreeMap<usize, Request>,
    ) -> bool {
        self.graph.matches(payload, edited, requests)
    }

    pub(super) fn artifacts(&self) -> &CheckedArtifacts {
        &self.graph.artifacts
    }

    pub(in crate::cargo::native) fn current(self) -> bool {
        self.checked().is_some()
    }

    pub(super) fn checked(self) -> Option<Arc<Graph>> {
        self.inputs
            .join()
            .expect("check graph validation worker panicked")
            .then_some(self.graph)
    }
}

pub(in crate::cargo::native) fn prefetch<'scope>(
    scope: &'scope Scope<'scope, '_>,
    jobs: usize,
) -> Option<Probe<'scope>> {
    if jobs < 2 || std::env::var_os("FLUX_EXPERIMENT_PREFETCH_CHECK_GRAPH").is_none() {
        return None;
    }
    let payload = enabled()?;
    let graph = LAST.lock().expect("check graph cache poisoned").clone()?;
    if graph.payload != payload {
        return None;
    }
    // Keep one slot for building the current requests and checking the edit.
    let workers = jobs.min(graph.requests.len().saturating_sub(1) / 8);
    let state = graph.clone();
    let inputs = std::thread::Builder::new()
        .spawn_scoped(scope, move || {
            state.artifacts.is_current(workers.saturating_sub(1).max(1))
        })
        .ok()?;
    Some(Probe { graph, inputs })
}

impl Graph {
    pub(super) fn record_addition(&self, proof: AdditionProof) {
        *self.addition.lock().expect("addition cache poisoned") = Some(proof);
    }

    pub(super) fn current(&self, workers: usize) -> bool {
        self.artifacts.is_current(workers)
    }

    fn matches(
        &self,
        payload: [u8; 32],
        edited: usize,
        requests: &BTreeMap<usize, Request>,
    ) -> bool {
        self.payload == payload && self.edited == edited && self.requests == *requests
    }
}

pub(super) fn enabled() -> Option<[u8; 32]> {
    (crate::daemon::serving() && std::env::var_os("FLUX_EXPERIMENT_CHECK_GRAPH").is_some())
        .then(crate::builtins::payload_checksum)
        .flatten()
}

pub(super) fn reuse(
    payload: [u8; 32],
    edited: usize,
    requests: &BTreeMap<usize, Request>,
    workers: usize,
) -> bool {
    let previous = LAST.lock().expect("check graph cache poisoned").clone();
    previous.is_some_and(|previous| {
        previous.matches(payload, edited, requests) && previous.artifacts.is_current(workers)
    })
}

pub(super) fn retains(
    payload: [u8; 32],
    edited: usize,
    requests: &BTreeMap<usize, Request>,
) -> bool {
    LAST.lock()
        .expect("check graph cache poisoned")
        .as_ref()
        .is_some_and(|graph| graph.matches(payload, edited, requests))
}

/// Both existing references and competing glob imports can observe a new
/// name. Check the built-ins and the exact archives of the whole graph.
/// The caller validates the source graph before accepting a check result.
pub(super) fn proves_unused(
    payload: [u8; 32],
    edited: usize,
    requests: &BTreeMap<usize, Request>,
    name: &str,
    workers: usize,
) -> Option<Arc<Graph>> {
    let graph = LAST.lock().expect("check graph cache poisoned").clone()?;
    if !graph.matches(payload, edited, requests) {
        return None;
    }
    {
        let mut absent = graph
            .absent_name
            .lock()
            .expect("check graph name proof poisoned");
        if absent.as_deref() != Some(name) {
            let started = requests[&edited].timings.then(std::time::Instant::now);
            let builtins = crate::builtins::active()?;
            let find = memchr::memmem::Finder::new(name);
            let name = flux_intern::Symbol::intern(name);
            if builtins
                .items
                .def_map
                .scopes
                .iter()
                .any(|scope| scope.values.contains_key(&name))
                || builtins
                    .items
                    .files
                    .values()
                    .any(|file| find.find(file.text().as_bytes()).is_some())
                || !graph.artifacts.lacks_name(name.as_str(), workers)
            {
                return None;
            }
            *absent = Some(name.to_string());
            if let Some(started) = started {
                eprintln!(
                    "checked new name against previous archives: {:.2?}",
                    started.elapsed()
                );
            }
        }
    }
    Some(graph)
}

pub(super) fn for_build(
    requests: &BTreeMap<usize, Request>,
    workers: usize,
) -> Option<(Arc<Graph>, usize, AdditionProof)> {
    let graph = LAST.lock().expect("check graph cache poisoned").clone()?;
    if enabled()? != graph.payload || graph.requests.len() != requests.len() {
        return None;
    }
    for (index, request) in requests {
        let checked = graph.requests.get(index)?;
        let mut projected = request.clone();
        projected.output = checked.output.clone();
        // A library of the check can use the archive of an earlier build.
        projected.check = checked.check;
        projected.jit = checked.jit;
        projected.metadata_only = checked.metadata_only;
        projected.timings = checked.timings;
        projected.native = checked.native.clone();
        projected.backend_jobs = checked.backend_jobs;
        projected.externs = request
            .externs
            .iter()
            .map(|(alias, output)| {
                let (dep, _) = requests
                    .iter()
                    .find(|(_, request)| &request.output == output)?;
                Some((alias.clone(), graph.requests.get(dep)?.output.clone()))
            })
            .collect::<Option<_>>()?;
        projected.externs.sort_unstable();
        let mut checked = checked.clone();
        checked.externs.sort_unstable();
        if projected != checked {
            return None;
        }
    }
    let addition = graph
        .addition
        .lock()
        .expect("addition cache poisoned")
        .clone()?;
    let edited = graph.edited;
    (addition.producer_sources.observed_inputs_current() && graph.current(workers))
        .then_some((graph, edited, addition))
}

pub(super) fn record(
    payload: [u8; 32],
    edited: usize,
    requests: &BTreeMap<usize, Request>,
    artifacts: CheckedArtifacts,
    workers: usize,
) {
    artifacts.start_name_filter(workers);
    let previous = LAST
        .lock()
        .expect("check graph cache poisoned")
        .replace(Arc::new(Graph {
            payload,
            edited,
            requests: requests.clone(),
            artifacts,
            absent_name: Mutex::new(None),
            addition: Mutex::new(None),
            libraries: Mutex::new(None),
        }));
    drop(previous);
}
