//! Reads the files of the last request before this one asks for them.
//!
//! A request compares sources, host tools and executables with their records
//! by content, and it learns which files those are step by step: a macro host
//! comes before the libraries that use it, and an executable comes last. A
//! finished request therefore notes the records that it looked at. The next
//! one reads them and their files on spare threads while it plans.
//!
//! Nothing here decides about reuse. The digests go into the caches of the
//! ordinary checks, which still look at every file and take a digest only for
//! the exact stamp under which a settled file was read.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::flib::freshness::{self, Snapshot};

/// What a noted path is.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Artifact {
    /// A build script or macro host.
    Host,
    Library,
    Executable,
}

type Reads = BTreeSet<(Artifact, PathBuf)>;

/// Reading many files at once stops scaling after a few threads.
const MAX_WORKERS: usize = 6;
/// Files that a thread takes at once.
const BATCH: usize = 8;

/// `None` outside of a request that reads ahead.
static NOTED: Mutex<Option<Reads>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes that this request compared an artifact with its record.
pub(crate) fn note(kind: Artifact, path: &Path) {
    if let Some(noted) = &mut *lock(&NOTED) {
        noted.insert((kind, path.to_owned()));
    }
}

/// The notes of one request, and the threads that read those of the last one.
pub struct ReadAhead {
    record: PathBuf,
    previous: Reads,
    queue: Arc<Queue>,
}

impl ReadAhead {
    /// Starts reading what `record` lists with up to `jobs` threads.
    #[must_use]
    pub fn start(record: PathBuf, jobs: usize) -> Self {
        let previous: Reads = std::fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        *lock(&NOTED) = Some(Reads::new());
        // Library records name the compiler. Each thread would hash it
        // without a stamp.
        let libraries = !previous.is_empty() && flux_metadata::builtins::identify_compiler();
        let queue = Arc::new(Queue::new(
            previous
                .iter()
                .filter(|(kind, _)| libraries || *kind != Artifact::Library)
                .cloned()
                .collect(),
            jobs,
        ));
        if !previous.is_empty() {
            for _ in 0..jobs.clamp(1, MAX_WORKERS) {
                let queue = Arc::clone(&queue);
                // Without a thread the checks read the files themselves.
                let _ = std::thread::Builder::new()
                    .name("read ahead".into())
                    .spawn(move || queue.work());
            }
        }
        Self {
            record,
            previous,
            queue,
        }
    }

    /// Whether the last request had host tools, which link with the defaults.
    pub fn has_hosts(&self) -> bool {
        self.previous
            .first()
            .is_some_and(|(kind, _)| *kind == Artifact::Host)
    }

    /// Writes the notes of a finished request if they add anything. Requests
    /// that stop early or skip a check leave the list as it is.
    pub fn finish(self) {
        let Some(noted) = lock(&NOTED).take() else {
            return;
        };
        if noted.is_subset(&self.previous) {
            return;
        }
        // Artifacts with another name have replaced most of an old list.
        let merged: Reads = self.previous.union(&noted).cloned().collect();
        let reads = if merged.len() > 2 * noted.len() + BATCH {
            noted
        } else {
            merged
        };
        if let Ok(bytes) = serde_json::to_vec(&reads) {
            let _ = self.record.parent().map(std::fs::create_dir_all);
            let _ = crate::flib::write_cache(&self.record, &bytes);
        }
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.queue.stopped.store(true, Ordering::Relaxed);
        self.queue.ready.notify_all();
        *lock(&NOTED) = None;
    }
}

struct Queue {
    jobs: usize,
    work: Mutex<Work>,
    ready: Condvar,
    stopped: AtomicBool,
}

#[derive(Default)]
struct Work {
    artifacts: VecDeque<(Artifact, PathBuf)>,
    macro_hosts: Vec<PathBuf>,
    files: VecDeque<PathBuf>,
    /// Crates that several hosts are built from appear in each of them.
    seen: HashSet<PathBuf>,
    /// Threads that can still add files.
    reading: usize,
}

enum Task {
    Artifact(Artifact, PathBuf),
    MacroHost(PathBuf),
    Files(Vec<PathBuf>),
}

impl Queue {
    fn new(artifacts: VecDeque<(Artifact, PathBuf)>, jobs: usize) -> Self {
        Self {
            jobs,
            work: Mutex::new(Work {
                artifacts,
                ..Work::default()
            }),
            ready: Condvar::new(),
            stopped: AtomicBool::new(false),
        }
    }

    fn next(&self) -> Option<Task> {
        let mut work = lock(&self.work);
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            if let Some((kind, path)) = work.artifacts.pop_front() {
                work.reading += 1;
                return Some(Task::Artifact(kind, path));
            }
            if let Some(path) = work.macro_hosts.pop() {
                return Some(Task::MacroHost(path));
            }
            if !work.files.is_empty() {
                let count = work.files.len().min(BATCH);
                return Some(Task::Files(work.files.drain(..count).collect()));
            }
            if work.reading == 0 {
                return None;
            }
            work = self
                .ready
                .wait(work)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn work(&self) {
        while let Some(task) = self.next() {
            match task {
                Task::Artifact(kind, path) => {
                    let mut files = Vec::new();
                    read_artifact(kind, &path, self.jobs, |snapshot| {
                        files.extend(snapshot.files().map(Path::to_owned));
                    });
                    let macro_host =
                        kind == Artifact::Host && crate::host_cache::is_macro_host(&path);
                    let mut work = lock(&self.work);
                    let work = &mut *work;
                    work.macro_hosts.extend(macro_host.then_some(path));
                    for file in files {
                        if work.seen.insert(file.clone()) {
                            work.files.push_back(file);
                        }
                    }
                    work.reading -= 1;
                    self.ready.notify_all();
                }
                Task::MacroHost(path) => flux_proc_macro_host::read_ahead(&path),
                Task::Files(files) => {
                    for file in files {
                        freshness::read_ahead(&file);
                    }
                }
            }
        }
    }
}

/// Reads the record of an artifact, and an artifact that is compared whole.
fn read_artifact(kind: Artifact, path: &Path, jobs: usize, mut visit: impl FnMut(&Snapshot)) {
    match kind {
        Artifact::Host => {
            for snapshot in crate::host_cache::recorded_snapshots(path) {
                visit(&snapshot);
            }
            crate::artifact_cache::read_ahead(path, 1);
        }
        Artifact::Library => {
            if let Some(snapshot) = crate::semantic::read_ahead(path) {
                visit(&snapshot);
            }
        }
        Artifact::Executable => {
            if let Some((snapshot, link)) = crate::artifact_cache::recorded(path) {
                visit(&snapshot);
                link.into_iter().for_each(crate::native_link::prefetch);
                // An edited executable is replaced, so nothing compares it.
                if snapshot.inputs_current() {
                    crate::artifact_cache::read_ahead(path, jobs);
                }
            }
        }
    }
}
