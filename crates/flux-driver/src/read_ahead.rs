//! Reads the files of the last request before this one asks for them.
//!
//! A request compares sources, host tools and executables with their records
//! by content, and it learns which files those are step by step: a macro host
//! comes before the libraries that use it, and an executable comes last. A
//! finished request therefore notes the records that it looked at. The next
//! one reads them and their files on spare threads while it plans.
//!
//! A file that differs from its record also starts what the compiler job of
//! its crate begins with, see [`compile_ahead`].
//!
//! Nothing here decides about reuse. The digests go into the caches of the
//! ordinary checks, which still look at every file and take a digest only for
//! the exact stamp under which a settled file was read.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::compile_ahead;
use crate::flib::executable::Stamp;
use crate::flib::freshness::{self, Snapshot};
use crate::semantic::ArchiveRead;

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
    /// Starts reading what `record` lists with up to `jobs` threads. A
    /// request that only checks reads the metadata of the libraries.
    #[must_use]
    pub fn start(record: PathBuf, jobs: usize, check: bool) -> Self {
        let previous: Reads = std::fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        *lock(&NOTED) = Some(Reads::new());
        // A daemon keeps the decoded built-in libraries.
        if !crate::session::daemon_serving() {
            compile_ahead::begin(jobs);
            if previous.is_empty() {
                // No request has finished here, so every crate compiles. The
                // first jobs would decode the built-in libraries on one thread
                // while the others wait for them.
                compile_ahead::edited();
            }
        }
        // Library records name the compiler. Each thread would hash it
        // without a stamp.
        let libraries = !previous.is_empty() && flux_metadata::builtins::identify_compiler();
        let queue = Arc::new(Queue {
            jobs,
            check,
            // `<workspace>/target/flux/plans/<record>`
            workspace: record.ancestors().nth(4).map(Path::to_owned),
            libraries: previous
                .iter()
                .filter(|(kind, _)| libraries && *kind == Artifact::Library)
                .map(|(_, path)| path.clone())
                .collect(),
            work: Mutex::new(Work {
                unordered: previous
                    .iter()
                    .filter(|(kind, _)| libraries || *kind != Artifact::Library)
                    .cloned()
                    .collect(),
                ..Work::default()
            }),
            ready: Condvar::new(),
            stopped: AtomicBool::new(false),
        });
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
        // An artifact that this request does not have looked edited.
        let misled = compile_ahead::end();
        if noted.is_subset(&self.previous) && !misled {
            return;
        }
        // Artifacts with another name have replaced most of an old list.
        let merged: Reads = self.previous.union(&noted).cloned().collect();
        let reads = if misled || merged.len() > 2 * noted.len() + BATCH {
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
        compile_ahead::end();
    }
}

struct Queue {
    jobs: usize,
    check: bool,
    workspace: Option<PathBuf>,
    libraries: Vec<PathBuf>,
    work: Mutex<Work>,
    ready: Condvar,
    stopped: AtomicBool,
}

#[derive(Default)]
struct Work {
    /// The artifacts of the list, before their sizes are known.
    unordered: Vec<(Artifact, PathBuf)>,
    artifacts: VecDeque<(Artifact, PathBuf)>,
    macro_hosts: Vec<PathBuf>,
    files: VecDeque<File>,
    /// The dependencies of an edited crate of the given kind.
    archives: VecDeque<(Artifact, PathBuf)>,
    /// Crates that several hosts are built from appear in each of them.
    seen: HashSet<PathBuf>,
    /// Threads whose task can still add others.
    working: usize,
}

/// A source file of a crate, and its digest in the record.
struct File {
    kind: Artifact,
    path: PathBuf,
    digest: [u8; 32],
}

enum Task {
    Order(Vec<(Artifact, PathBuf)>),
    Artifact(Artifact, PathBuf),
    MacroHost(PathBuf),
    Archive(Artifact, PathBuf),
    Files(Vec<File>),
}

impl Queue {
    fn next(&self) -> Option<Task> {
        let mut work = lock(&self.work);
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(task) = work.next() {
                work.working += 1;
                return Some(task);
            }
            if work.working == 0 {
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
                Task::Order(artifacts) => self.order(artifacts),
                Task::Artifact(kind, path) => self.read_artifact(kind, path),
                Task::MacroHost(path) => flux_proc_macro_host::read_ahead(&path),
                Task::Archive(kind, path) => {
                    let read = if self.check || kind == Artifact::Library {
                        ArchiveRead::Metadata
                    } else {
                        ArchiveRead::Full
                    };
                    compile_ahead::read_archive(&path, read);
                }
                Task::Files(files) => {
                    for file in files {
                        // Hosts are built in another way.
                        if !freshness::read_ahead(&file.path, &file.digest)
                            && file.kind != Artifact::Host
                        {
                            self.edited(file.kind);
                        }
                    }
                }
            }
            lock(&self.work).working -= 1;
            self.ready.notify_all();
        }
    }

    /// Queues the artifacts. An executable tells first whether there is an
    /// edit, hosts are checked before libraries, and a large archive takes
    /// longest to verify.
    fn order(&self, mut artifacts: Vec<(Artifact, PathBuf)>) {
        if crate::session::daemon_serving() {
            // The process has read the settled ones for an earlier request.
            artifacts.retain(|(_, path)| Stamp::settled_file(path).is_none());
        }
        artifacts.sort_by_cached_key(|(kind, path)| {
            let rank = match kind {
                Artifact::Executable => 0,
                Artifact::Host => 1,
                Artifact::Library => 2,
            };
            (rank, Reverse(file_len(path)))
        });
        lock(&self.work).artifacts = artifacts.into();
    }

    /// Reads the record of an artifact, and an artifact that is compared
    /// whole. Queues the sources behind it.
    fn read_artifact(&self, kind: Artifact, path: PathBuf) {
        let snapshots = match kind {
            Artifact::Host => {
                let snapshots = crate::host_cache::recorded_snapshots(&path);
                crate::artifact_cache::read_ahead(&path, 1);
                snapshots
            }
            Artifact::Library => Vec::from_iter(crate::semantic::read_ahead(&path)),
            Artifact::Executable => {
                let Some((snapshot, link)) = crate::artifact_cache::recorded(&path) else {
                    return;
                };
                link.into_iter().for_each(crate::native_link::prefetch);
                // An edited executable is replaced, so nothing compares it.
                if snapshot.inputs_current() {
                    crate::artifact_cache::read_ahead(&path, self.jobs);
                } else {
                    self.edited(kind);
                }
                return;
            }
        };
        let macro_host = kind == Artifact::Host && crate::host_cache::is_macro_host(&path);
        let mut work = lock(&self.work);
        let work = &mut *work;
        work.macro_hosts.extend(macro_host.then_some(path));
        for (path, digest) in snapshots.iter().flat_map(Snapshot::files) {
            if !work.seen.insert(path.to_owned()) {
                continue;
            }
            let file = File {
                kind,
                path: path.to_owned(),
                digest: *digest,
            };
            // Only the package's own files are likely to change.
            match &self.workspace {
                Some(root) if path.starts_with(root) => work.files.push_front(file),
                _ => work.files.push_back(file),
            }
        }
    }

    /// Prepares the compiler job of a crate with an edited file.
    fn edited(&self, kind: Artifact) {
        if !compile_ahead::edited() {
            return;
        }
        let mut archives = self.libraries.clone();
        archives.sort_by_cached_key(|path| Reverse(file_len(path)));
        let mut work = lock(&self.work);
        work.archives
            .extend(archives.into_iter().map(|path| (kind, path)));
    }
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |metadata| metadata.len())
}

impl Work {
    fn next(&mut self) -> Option<Task> {
        if !self.unordered.is_empty() {
            return Some(Task::Order(std::mem::take(&mut self.unordered)));
        }
        if let Some((kind, path)) = self.artifacts.pop_front() {
            return Some(Task::Artifact(kind, path));
        }
        if let Some(path) = self.macro_hosts.pop() {
            return Some(Task::MacroHost(path));
        }
        if let Some((kind, path)) = self.archives.pop_front() {
            return Some(Task::Archive(kind, path));
        }
        if self.files.is_empty() {
            return None;
        }
        let count = self.files.len().min(BATCH);
        Some(Task::Files(self.files.drain(..count).collect()))
    }
}
