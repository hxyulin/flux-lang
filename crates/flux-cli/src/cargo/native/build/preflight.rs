//! Validates settled libraries in batches before scheduling a warm build.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::{Scope, ScopedJoinHandle};

use crate::build::SourceInput;
use crate::flib::semantic::{CheckedArtifacts, FreshArtifacts};
use crate::flib_build::ExternalLibraries;
use crate::{BuildOptions, CrateType};

use super::Request;

struct Proof {
    builtins: [u8; 32],
    requests: BTreeMap<usize, Request>,
    fresh: BTreeSet<usize>,
    artifacts: CheckedArtifacts,
}

static LAST: Mutex<Option<Arc<Proof>>> = Mutex::new(None);

pub(in crate::cargo::native) struct Probe<'scope> {
    proof: Arc<Proof>,
    current: ScopedJoinHandle<'scope, bool>,
}

/// Validates the last library graph after host tools finish, while the
/// current requests are still being assembled.
pub(in crate::cargo::native) fn prefetch<'scope>(
    scope: &'scope Scope<'scope, '_>,
    output: &Path,
    jobs: usize,
) -> Option<Probe<'scope>> {
    if !cfg!(unix)
        || jobs < 2
        || !crate::daemon::serving()
        || std::env::var_os("FLUX_EXPERIMENT_BATCH_LIBRARY_FRESHNESS").is_none()
    {
        return None;
    }
    let proof = LAST
        .lock()
        .expect("library freshness cache poisoned")
        .clone()?;
    if proof.fresh.len() < 8
        || !proof.requests.last_key_value().is_some_and(|(_, request)| {
            !request.check && !request.library && request.output == output
        })
    {
        return None;
    }
    let workers = (jobs - 1).min(proof.fresh.len().div_ceil(8));
    let previous = proof.clone();
    let current = std::thread::Builder::new()
        .spawn_scoped(scope, move || previous.artifacts.is_current(workers))
        .ok()?;
    Some(Probe { proof, current })
}

pub(super) fn libraries<'a>(
    requests: &BTreeMap<usize, Request>,
    sources: &[SourceInput],
    directory: &Path,
    options: BuildOptions,
    jobs: usize,
    dependency_files: &(impl Fn(usize) -> Result<Vec<&'a Path>, String> + Sync),
    probe: Option<Probe<'_>>,
) -> BTreeSet<usize> {
    let builtins = crate::builtins::strategy_scope(options.panic_strategy)
        .ok()
        .and_then(|_strategy| crate::builtins::payload_checksum());
    let (previous, checked) = match probe {
        Some(probe) => (
            Some(probe.proof),
            Some(
                probe
                    .current
                    .join()
                    .expect("library validation worker panicked"),
            ),
        ),
        None => (
            LAST.lock()
                .expect("library freshness cache poisoned")
                .clone(),
            None,
        ),
    };
    if let Some(previous) = previous
        && Some(previous.builtins) == builtins
        && previous.requests == *requests
        && previous
            .fresh
            .iter()
            .map(|index| &requests[index])
            .filter(|request| request.macros.is_some())
            .all(|request| request.source().is_ok())
        && checked.unwrap_or_else(|| {
            previous
                .artifacts
                .is_current(jobs.min(previous.fresh.len().div_ceil(8)).max(1))
        })
    {
        if options.timings {
            if checked.is_some() {
                eprintln!("used prefetched library freshness proof");
            } else {
                eprintln!("reused library freshness proof");
            }
        }
        return previous.fresh.clone();
    }
    let candidates: Vec<_> = requests
        .iter()
        .filter_map(|(&index, request)| request.library.then_some(index))
        .collect();
    let validation = FreshArtifacts::for_check_validation(directory);
    let fresh = |index| {
        let request: &Request = &requests[&index];
        let (Ok(source), Ok(files)) = (request.source(), dependency_files(index)) else {
            return false;
        };
        crate::flib_build::is_fresh_with_capability(
            &source,
            &request.output,
            options,
            ExternalLibraries {
                externs: &request.externs,
                dependency_files: Some(&files),
                cache: Some(&validation),
            },
            CrateType::Lib,
            request.metadata_only,
            &validation,
        )
        .unwrap_or(false)
    };
    let workers = jobs.min(candidates.len().div_ceil(8)).max(1);
    let probe = |chunk: &[usize]| {
        chunk
            .iter()
            .copied()
            .filter(|&index| fresh(index))
            .collect::<Vec<_>>()
    };
    let verified = std::thread::scope(|scope| {
        let mut chunks = candidates.chunks(candidates.len().div_ceil(workers).max(1));
        let first = chunks.next().unwrap_or_default();
        let helpers: Vec<_> = chunks
            .map(|chunk| scope.spawn(move || probe(chunk)))
            .collect();
        let mut verified = probe(first);
        for helper in helpers {
            verified.extend(helper.join().expect("library freshness worker panicked"));
        }
        verified
    });
    if !validation.validation_is_current() {
        return BTreeSet::new();
    }

    // The resolver read the old graph. In dependency order, accept only
    // libraries whose own archive and every dependency can stay in place.
    let mut done = BTreeSet::new();
    for index in verified {
        if validation.has_validated_artifact(&requests[&index].output)
            && sources[index]
                .dependencies
                .iter()
                .all(|(_, dependency)| done.contains(dependency))
        {
            done.insert(index);
        }
    }
    if !done.is_empty()
        && let Some(builtins) = builtins
        && let Some(artifacts) =
            validation.library_proof(done.iter().map(|index| requests[index].output.as_path()))
    {
        let previous = LAST
            .lock()
            .expect("library freshness cache poisoned")
            .replace(Arc::new(Proof {
                builtins,
                requests: requests.clone(),
                fresh: done.clone(),
                artifacts,
            }));
        drop(previous);
    }
    done
}
