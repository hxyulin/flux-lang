//! Starts what a compiler job begins with while its request still checks
//! other artifacts.
//!
//! An edited file is found long before its crate compiles: the hosts and the
//! libraries of the package are checked first. The built-in libraries that
//! the job decodes do not depend on those checks. Neither do the checksums of
//! its dependencies, which are taken under the stamp of the settled file that
//! was read. A job that does not find its input here loads it as before.
//!
//! A clean build has nothing to check. Its first jobs all need the built-in
//! libraries, which one load with the threads of all jobs gives them sooner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};

use flux_syntax::PanicStrategy;

use crate::flib::executable::Stamp;
use crate::semantic::{ArchiveRead, DependencyState, FreshArtifacts, Resolved};

/// Archives held for later jobs, which a request with many crates would
/// otherwise keep in memory until its end.
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// With fewer jobs the checks need the threads themselves.
const MIN_JOBS: usize = 4;

static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

#[derive(Default)]
struct Request {
    jobs: usize,
    /// An edited file was found, so a job is going to run.
    edited: bool,
    strategy: Option<PanicStrategy>,
    state: Option<(PanicStrategy, Receiver<DependencyState>)>,
    archives: BTreeMap<PathBuf, (Stamp, ArchiveRead, Resolved)>,
    archive_bytes: u64,
    started: bool,
    used: bool,
}

fn request() -> MutexGuard<'static, Option<Request>> {
    REQUEST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lets the running request load ahead with `jobs` threads.
pub(crate) fn begin(jobs: usize) {
    *request() = (jobs >= MIN_JOBS).then(|| Request {
        jobs,
        ..Request::default()
    });
}

/// Drops what no job took. Returns whether a load was for nothing.
pub(crate) fn end() -> bool {
    let ended = request().take();
    ended.is_some_and(|request| request.started && !request.used)
}

/// Names the built-in libraries of the request, which are selected already.
pub fn built_ins_selected(strategy: PanicStrategy) {
    if let Some(request) = &mut *request()
        && crate::builtins::has_staged_libraries()
    {
        request.strategy = Some(strategy);
        request.start();
    }
}

/// Reports that a crate has an edited file. Returns whether this is the first
/// report, which the caller follows by reading the dependencies.
pub(crate) fn edited() -> bool {
    let mut request = request();
    let Some(request) = &mut *request else {
        return false;
    };
    let first = !std::mem::replace(&mut request.edited, true);
    request.start();
    first
}

impl Request {
    /// Decodes the built-in libraries once both reports are in.
    fn start(&mut self) {
        let Some(strategy) = self.strategy.filter(|_| self.edited && !self.started) else {
            return;
        };
        self.started = true;
        let jobs = self.jobs;
        let (ready, state) = channel();
        let decode = move || {
            let Ok(_strategy) = crate::builtins::strategy_scope(strategy) else {
                return;
            };
            crate::backend_workers::with_limit(jobs, || {
                // The job reports a suite that cannot be decoded.
                let _ = crate::builtins::activate_selected_while(crate::builtins::Overlap {
                    layout: &mut |_| {},
                    interface: &mut |db, items, sigs, indices| {
                        if let Ok(state) = DependencyState::from_interface(db, items, sigs, indices)
                        {
                            let _ = ready.send(state);
                        }
                    },
                });
            });
        };
        // Without a thread the job decodes them.
        if std::thread::Builder::new()
            .name("built-ins ahead".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(decode)
            .is_ok()
        {
            self.state = Some((strategy, state));
        }
    }
}

/// The dependency state that a job starts with, for the first job that asks.
/// The function bodies of the built-in libraries may still be decoding.
pub(crate) fn take_state() -> Option<DependencyState> {
    let strategy = crate::builtins::selected_strategy();
    let state = {
        let mut request = request();
        let request = request.as_mut()?;
        let (_, state) = request.state.take_if(|(loaded, _)| *loaded == strategy)?;
        request.used = true;
        state
    };
    state.recv().ok()
}

/// Reads and verifies a settled archive for a later job.
pub(crate) fn read_archive(path: &Path, read: ArchiveRead) {
    let Some(stamp) = Stamp::settled_file(path) else {
        return;
    };
    let size = std::fs::metadata(path).map_or(0, |metadata| metadata.len());
    {
        let mut request = request();
        let Some(request) = &mut *request else {
            return;
        };
        if request.archive_bytes + size > MAX_ARCHIVE_BYTES {
            return;
        }
        request.archive_bytes += size;
    }
    let directory = path.parent().unwrap_or(Path::new(""));
    let artifacts = FreshArtifacts::for_outputs(directory);
    if let Ok(archive) = artifacts.read_resolved(path, read)
        && Stamp::settled_file(path) == Some(stamp)
        && let Some(request) = &mut *request()
    {
        request
            .archives
            .insert(path.to_owned(), (stamp, read, archive));
    }
}

/// The archive at `path` if it was read ahead in the same way and under
/// `stamp`. The caller reads the file itself otherwise.
pub(crate) fn take_archive(path: &Path, stamp: Stamp, read: ArchiveRead) -> Option<Resolved> {
    let mut request = request();
    let archives = &mut request.as_mut()?.archives;
    let (seen, how, _) = archives.get(path)?;
    if (*seen, *how) != (stamp, read) {
        return None;
    }
    archives.remove(path).map(|(_, _, archive)| archive)
}
