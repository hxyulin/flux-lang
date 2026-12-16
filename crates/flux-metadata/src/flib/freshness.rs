//! Content snapshots used to decide whether a package artifact can be reused.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use flux_hir::flib::{CrateIndices, Decode, Decoder, Encode, Encoder, Error};

use flux_hir::{CrateId, ItemTree};

use super::observation::{Moment, Observed};
use super::{BoundedCache, digest, executable::Stamp};

const MAX_FILE_DIGESTS: usize = 16384;
static DIGESTS: Mutex<BoundedCache<Stamp, [u8; 32]>> =
    Mutex::new(BoundedCache::new(MAX_FILE_DIGESTS));

/// Clears the bounded in-memory file digest cache.
pub fn clear_cache() {
    DIGESTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

/// Returns the number of cached file digests currently retained in memory.
pub fn cache_len() -> usize {
    DIGESTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
}

/// Hashes a file's contents. A daemon checks the same unchanged sources on
/// every request, so the hash of a settled file is kept for its stamp.
fn file_digest(path: &Path) -> Option<[u8; 32]> {
    use std::io::Read;
    static OBSERVED: Observed<[u8; 32]> = Observed::new();
    let digests = || DIGESTS.lock().unwrap_or_else(|error| error.into_inner());
    let file_stamp = |metadata: &std::fs::Metadata| metadata.is_file().then(|| Stamp::of(metadata));
    if let Some(stamp) = std::fs::metadata(path).ok().as_ref().and_then(file_stamp) {
        let known = match Moment::of(stamp) {
            Some(moment) => OBSERVED.get(moment),
            None if stamp.settled() => digests().get(&stamp).copied(),
            None => None,
        };
        if known.is_some() {
            return known;
        }
    }
    let mut file = std::fs::File::open(path).ok()?;
    let before = file_stamp(&file.metadata().ok()?);
    let settled = before.is_some_and(|stamp| stamp.settled());
    let moment = before.and_then(Moment::of);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let hash = digest(&bytes);
    if let Some(before) = before
        && (settled || moment.is_some())
        && Stamp::of(&file.metadata().ok()?) == before
    {
        match moment {
            Some(moment) => OBSERVED.insert(moment, hash),
            None => {
                digests().insert(before, hash);
            }
        }
    }
    Some(hash)
}

/// Reads a file now so that a check of this process finds its digest.
/// Returns whether the file has the recorded content.
pub fn read_ahead(path: &Path, recorded: &[u8; 32]) -> bool {
    file_digest(path).as_ref() == Some(recorded)
}

/// Threads that check the files of one snapshot.
static WORKERS: AtomicUsize = AtomicUsize::new(1);
/// Reading many files at once stops scaling after a few threads.
const MAX_WORKERS: usize = 4;

/// Lets large snapshots use up to `jobs` threads, within a fixed limit.
pub fn set_jobs(jobs: usize) {
    WORKERS.store(jobs.clamp(1, MAX_WORKERS), Ordering::Relaxed);
}

const MAGIC: &[u8; 8] = b"FLUXFRSH";
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Input {
    path: PathBuf,
    /// Missing candidates are recorded too: adding `m.rs` next to `m/mod.rs`
    /// changes module resolution even when previously loaded files are unchanged.
    state: Option<(PathBuf, [u8; 32])>,
}

/// Files that matched checked contents and their directory proofs.
/// Directory identity lets unrelated edits in a shared directory proceed.
#[derive(Default)]
pub struct CheckedSources {
    directories: Vec<CheckedDirectory>,
    files: Vec<(PathBuf, Stamp)>,
    alias_parents: Vec<(PathBuf, PathBuf)>,
    fallback: Vec<Input>,
}

#[derive(Default)]
struct SourceProofBuilder {
    directories: BTreeMap<PathBuf, Stamp>,
    files: BTreeMap<PathBuf, Stamp>,
    missing: BTreeMap<PathBuf, (Stamp, BTreeSet<PathBuf>)>,
    alias_parents: BTreeMap<PathBuf, PathBuf>,
    fallback: BTreeSet<Input>,
}

struct CheckedDirectory {
    path: PathBuf,
    identity: Stamp,
    missing: Option<MissingInputs>,
}

struct MissingInputs {
    stamp: Stamp,
    paths: Vec<PathBuf>,
}

impl CheckedDirectory {
    fn is_current(&self) -> bool {
        std::fs::symlink_metadata(&self.path).is_ok_and(|entry| {
            let stamp = Stamp::of(&entry);
            entry.is_dir()
                && self.identity.same_file(stamp)
                && self.missing.as_ref().is_none_or(|missing| {
                    missing.stamp == stamp || missing.paths.iter().all(|path| missing_path(path))
                })
        })
    }
}

impl CheckedSources {
    pub fn path_count(&self) -> usize {
        self.directories.len()
            + self.files.len()
            + self.alias_parents.len()
            + self.fallback.len()
            + self
                .directories
                .iter()
                .filter_map(|directory| directory.missing.as_ref())
                .map(|missing| missing.paths.len())
                .sum::<usize>()
    }

    pub fn capture<'a>(snapshots: impl Iterator<Item = &'a Snapshot>) -> Self {
        Self::from_inputs(snapshots.flat_map(|snapshot| &snapshot.inputs))
    }

    fn from_inputs<'a>(inputs: impl Iterator<Item = &'a Input>) -> Self {
        let mut builder = SourceProofBuilder::default();
        for input in inputs {
            let remembered = if input.state.is_none() {
                builder.remember_missing(&input.path)
            } else {
                builder.remember(input)
            };
            if !remembered {
                builder.fallback.insert(input.clone());
            }
        }
        let directories = builder
            .directories
            .into_iter()
            .map(|(path, identity)| {
                let missing = builder
                    .missing
                    .remove(&path)
                    .map(|(stamp, paths)| MissingInputs {
                        stamp,
                        paths: paths.into_iter().collect(),
                    });
                CheckedDirectory {
                    path,
                    identity,
                    missing,
                }
            })
            .collect();
        debug_assert!(builder.missing.is_empty());
        Self {
            directories,
            files: builder.files.into_iter().collect(),
            alias_parents: builder.alias_parents.into_iter().collect(),
            fallback: builder.fallback.into_iter().collect(),
        }
    }

    pub fn is_current(&self) -> bool {
        self.chunk_is_current(0, 1)
    }

    pub fn chunk_is_current(&self, index: usize, workers: usize) -> bool {
        validation_chunk(&self.directories, index, workers)
            .iter()
            .all(CheckedDirectory::is_current)
            && validation_chunk(&self.alias_parents, index, workers)
                .iter()
                .all(|(path, resolved)| path.canonicalize().ok().as_ref() == Some(resolved))
            && validation_chunk(&self.files, index, workers)
                .iter()
                .all(|(path, stamp)| {
                    std::fs::symlink_metadata(path).is_ok_and(|file| Stamp::of(&file) == *stamp)
                })
            && validation_chunk(&self.fallback, index, workers)
                .iter()
                .all(Input::current)
    }
}

pub fn validation_chunk<T>(items: &[T], index: usize, workers: usize) -> &[T] {
    items
        .chunks(items.len().div_ceil(workers).max(1))
        .nth(index)
        .unwrap_or_default()
}

/// Observe real parent directories up to a previously observed ancestor.
pub fn regular_parents(
    path: &Path,
    known: &BTreeMap<PathBuf, Stamp>,
) -> Option<Vec<(PathBuf, Stamp)>> {
    let mut parents = Vec::new();
    for parent in path.ancestors().skip(1) {
        if known.contains_key(parent) {
            break;
        }
        let directory = std::fs::symlink_metadata(parent).ok()?;
        if !directory.is_dir() {
            return None;
        }
        parents.push((parent.to_owned(), Stamp::of(&directory)));
    }
    Some(parents)
}

impl SourceProofBuilder {
    fn remember_missing(&mut self, path: &Path) -> bool {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return false;
        }
        // An unchanged directory also proves its missing direct entries
        // stayed missing. Use the first missing component of a deeper path.
        let mut missing = path;
        let (directory, stamp) = loop {
            let Some(parent) = missing.parent() else {
                return false;
            };
            match std::fs::symlink_metadata(parent) {
                Ok(metadata) if metadata.is_dir() => break (parent, Stamp::of(&metadata)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing = parent,
                _ => return false,
            }
        };
        let Some(parents) = regular_parents(missing, &self.directories) else {
            return false;
        };
        if !stamp.settled()
            || !missing_path(missing)
            || !std::fs::symlink_metadata(directory)
                .is_ok_and(|entry| entry.is_dir() && Stamp::of(&entry) == stamp)
        {
            return false;
        }
        let (old_stamp, paths) = self
            .missing
            .entry(directory.to_owned())
            .or_insert_with(|| (stamp, BTreeSet::new()));
        if *old_stamp != stamp {
            return false;
        }
        paths.insert(path.to_owned());
        self.directories.extend(parents);
        true
    }

    fn remember(&mut self, input: &Input) -> bool {
        let Some((resolved, digest)) = &input.state else {
            return false;
        };
        let path = &input.path;
        if !path.is_absolute() {
            return false;
        }
        let alias_parent = if path == resolved {
            None
        } else {
            let (Some(parent), Some(canonical)) = (path.parent(), resolved.parent()) else {
                return false;
            };
            // Files reached through an aliased directory can share a
            // canonicalization check if their own names resolve directly.
            if path.file_name() != resolved.file_name()
                || path.canonicalize().ok().as_ref() != Some(resolved)
                || !self.alias_parents.get(parent).map_or_else(
                    || parent.canonicalize().ok().as_deref() == Some(canonical),
                    |observed| observed == canonical,
                )
            {
                return false;
            }
            Some((parent, canonical))
        };
        let Ok(file) = std::fs::symlink_metadata(resolved) else {
            return false;
        };
        let stamp = Stamp::of(&file);
        if !file.is_file() || !stamp.settled() {
            return false;
        }
        let Some(parents) = regular_parents(resolved, &self.directories) else {
            return false;
        };
        if file_digest(resolved) != Some(*digest)
            || !std::fs::symlink_metadata(resolved).is_ok_and(|file| Stamp::of(&file) == stamp)
            || self
                .files
                .get(resolved)
                .is_some_and(|prior| *prior != stamp)
        {
            return false;
        }
        if let Some((parent, canonical)) = alias_parent {
            self.alias_parents
                .entry(parent.to_owned())
                .or_insert_with(|| canonical.to_owned());
        }
        self.directories.extend(parents);
        self.files.insert(resolved.clone(), stamp);
        true
    }
}

impl Input {
    fn current(&self) -> bool {
        match &self.state {
            Some((resolved, hash)) => {
                self.path.canonicalize().as_ref().ok() == Some(resolved)
                    && file_digest(&self.path) == Some(*hash)
            }
            None => missing_path(&self.path),
        }
    }
}

/// The regular files of a directory under their exact names.
struct Listing {
    canonical: PathBuf,
    files: HashSet<OsString>,
}

impl Listing {
    fn read(directory: &Path) -> Option<Self> {
        let canonical = directory.canonicalize().ok()?;
        let mut files = HashSet::new();
        for entry in std::fs::read_dir(&canonical).ok()? {
            let entry = entry.ok()?;
            if entry.file_type().ok()?.is_file() {
                files.insert(entry.file_name());
            }
        }
        Some(Self { canonical, files })
    }

    /// Whether `path`, an entry of this directory, is the file `resolved`.
    fn resolves(&self, path: &Path, resolved: &Path) -> bool {
        path.file_name().is_some_and(|name| {
            self.files.contains(name)
                && resolved.file_name() == Some(name)
                && resolved.parent() == Some(&self.canonical)
        })
    }
}

/// Inputs of one directory. From this many on, reading the directory once
/// costs less than resolving each path.
const MIN_LISTED: usize = 3;
/// Inputs that a thread checks before it takes the next group.
const GROUP: usize = 32;

fn group_is_current(directory: &Path, inputs: &[&Input]) -> bool {
    let files = inputs.iter().filter(|input| input.state.is_some());
    let listing = (files.count() >= MIN_LISTED)
        .then(|| Listing::read(directory))
        .flatten();
    inputs.iter().all(|input| match (&input.state, &listing) {
        (Some((resolved, hash)), Some(listing)) if listing.resolves(&input.path, resolved) => {
            file_digest(&input.path) == Some(*hash)
        }
        _ => input.current(),
    })
}

fn inputs_are_current(inputs: &[Input]) -> bool {
    if inputs.len() < MIN_LISTED {
        return inputs.iter().all(Input::current);
    }
    let mut directories = BTreeMap::<&Path, Vec<&Input>>::new();
    for input in inputs {
        let directory = input.path.parent().unwrap_or(Path::new(""));
        directories.entry(directory).or_default().push(input);
    }
    let groups: Vec<_> = directories
        .iter()
        .flat_map(|(directory, inputs)| inputs.chunks(GROUP).map(|group| (*directory, group)))
        .collect();
    let next = AtomicUsize::new(0);
    let current = AtomicBool::new(true);
    let check = || {
        while current.load(Ordering::Relaxed)
            && let Some((directory, group)) = groups.get(next.fetch_add(1, Ordering::Relaxed))
        {
            if !group_is_current(directory, group) {
                current.store(false, Ordering::Relaxed);
            }
        }
    };
    let workers = WORKERS
        .load(Ordering::Relaxed)
        .min(inputs.len() / (2 * GROUP))
        .min(groups.len());
    std::thread::scope(|scope| {
        for _ in 1..workers {
            // The other threads take the groups of one that cannot start.
            let _ = std::thread::Builder::new().spawn_scoped(scope, check);
        }
        check();
    });
    current.into_inner()
}

fn missing_path(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Inputs observed while compiling one crate under an explicit configuration.
/// Request configuration bytes must include the root path, crate identity,
/// edition, cfg, target, target kind, and every semantic/codegen option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    compiler: [u8; 32],
    configuration: Vec<u8>,
    compilation_directory: PathBuf,
    dependencies: Vec<[u8; 32]>,
    environment: Option<BTreeMap<String, String>>,
    inputs: Vec<Input>,
    observed_environment: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MacroFreshness {
    Reexpand,
    Cargo,
}

enum RootSource<'a> {
    Physical,
    Generated { path: &'a Path, text: &'a str },
    Projected([u8; 32]),
    MacroWrapper,
}

impl Snapshot {
    /// Validates the physical inputs of a transient compilation of a checked
    /// source prefix. Keep this observation separate from artifact freshness.
    pub fn observe_projection(
        items: &ItemTree,
        krate: CrateId,
        indices: &CrateIndices,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        physical: [u8; 32],
    ) -> Result<Option<Self>, String> {
        Self::capture_checked_root(
            items,
            krate,
            indices,
            configuration,
            dependencies,
            RootSource::Projected(physical),
            MacroFreshness::Reexpand,
        )
    }

    /// Captures checked physical sources, or declines reuse for untracked inputs.
    /// Call only after complete successful HIR lowering and checking. Includes
    /// and environment macros use the HIR input trace. Actual host invocations
    /// decline this pre-expansion path; importing unused macros does not.
    pub fn capture(
        items: &ItemTree,
        krate: CrateId,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
    ) -> Result<Option<Self>, String> {
        Self::capture_with_indices(
            items,
            krate,
            &CrateIndices::collect(items, krate),
            configuration,
            dependencies,
            MacroFreshness::Reexpand,
        )
    }

    pub fn capture_with_indices(
        items: &ItemTree,
        krate: CrateId,
        indices: &CrateIndices,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        macros: MacroFreshness,
    ) -> Result<Option<Self>, String> {
        Self::capture_checked_root(
            items,
            krate,
            indices,
            configuration,
            dependencies,
            RootSource::Physical,
            macros,
        )
    }

    /// The wrapper has an empty synthetic source. Its checked request contains
    /// the verified export descriptors, and its root path names the host binary.
    pub fn capture_macro_wrapper(
        items: &ItemTree,
        krate: CrateId,
        indices: &CrateIndices,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
    ) -> Result<Option<Self>, String> {
        Self::capture_checked_root(
            items,
            krate,
            indices,
            configuration,
            dependencies,
            RootSource::MacroWrapper,
            MacroFreshness::Reexpand,
        )
    }

    /// A generated wrapper is reusable only with its exact generated text in
    /// configuration and the original physical root checked against disk.
    pub fn capture_generated(
        items: &ItemTree,
        krate: CrateId,
        configuration: &[u8],
        original: Option<(&Path, &str)>,
    ) -> Result<Option<Self>, String> {
        Self::capture_checked_root(
            items,
            krate,
            &CrateIndices::collect(items, krate),
            configuration,
            &[],
            original.map_or(RootSource::Physical, |(path, text)| RootSource::Generated {
                path,
                text,
            }),
            MacroFreshness::Reexpand,
        )
    }

    fn capture_checked_root(
        items: &ItemTree,
        krate: CrateId,
        indices: &CrateIndices,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        root_source: RootSource<'_>,
        macros: MacroFreshness,
    ) -> Result<Option<Self>, String> {
        let data = items
            .crates
            .get(krate.0 as usize)
            .ok_or("invalid snapshot crate")?;
        // Cargo's contract uses explicit host tracking. Keep re-expanding when
        // the host cannot report dependencies or has tracked inputs to check.
        let Some((tracked_files, tracked_env)) = data.with_tracked_inputs(|trace| {
            let check_macros =
                macros == MacroFreshness::Cargo && !data.macro_inputs_require_expansion();
            (check_macros || trace.macro_outputs.is_empty())
                .then(|| (trace.files.clone(), trace.environment.clone()))
        }) else {
            return Ok(None);
        };
        let current = std::env::current_dir()
            .map_err(|e| format!("cannot snapshot compilation directory: {e}"))?;
        let root = items.modules[data.root].file;
        let mut inputs = BTreeMap::new();
        for &id in &indices.files {
            let id = flux_hir::FileId(id);
            let file = items.files.get(&id).ok_or("missing snapshot source")?;
            if file.expansion_of.is_some() {
                continue;
            }
            let path = absolute(&current, &file.path);
            let Some(content) = file_digest(&path) else {
                return Ok(None);
            };
            let matches_source = match root_source {
                RootSource::MacroWrapper if id == root => file.text().is_empty(),
                RootSource::Projected(physical) if id == root => content == physical,
                RootSource::Generated {
                    path: original,
                    text,
                } if id == root && absolute(&current, original) == path => {
                    content == digest(text.as_bytes())
                }
                _ => content == digest(file.text().as_bytes()),
            };
            if !matches_source {
                return Ok(None);
            }
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                return Ok(None);
            };
            if path.to_str().is_none() || resolved.to_str().is_none() {
                return Ok(None);
            }
            inputs.insert(
                path.clone(),
                Input {
                    path: path.clone(),
                    state: Some((resolved, content)),
                },
            );
            if id != root
                && let Some(candidate) = alternative_module(&path)
            {
                match std::fs::symlink_metadata(&candidate) {
                    // Without module-lookup tracing we cannot distinguish an
                    // explicit path from an alternate created during checking.
                    Ok(_) => return Ok(None),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        inputs.entry(candidate.clone()).or_insert(Input {
                            path: candidate,
                            state: None,
                        });
                    }
                    Err(_) => return Ok(None),
                }
            }
        }
        for (path, hash) in &tracked_files {
            let path = absolute(&current, path);
            if file_digest(&path) != Some(*hash) {
                return Ok(None);
            }
            let Ok(resolved) = std::fs::canonicalize(&path) else {
                return Ok(None);
            };
            if path.to_str().is_none() || resolved.to_str().is_none() {
                return Ok(None);
            }
            let input = Input {
                path: path.clone(),
                state: Some((resolved, *hash)),
            };
            if inputs.get(&path).is_some_and(|old| old != &input) {
                return Ok(None);
            }
            inputs.insert(path, input);
        }
        for (key, expected) in &tracked_env {
            if read_environment(key, data.environment.as_deref())?.as_ref() != expected.as_ref() {
                return Ok(None);
            }
        }
        if inputs.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            compiler: super::compiler_identity()?,
            configuration: configuration.to_vec(),
            compilation_directory: current,
            dependencies: dependencies.to_vec(),
            environment: data.environment.as_ref().map(|e| e.as_ref().clone()),
            inputs: inputs.into_values().collect(),
            observed_environment: tracked_env,
        }))
    }

    /// Compares current file contents, symlink resolution, configuration and dependencies.
    /// Unreadable or missing files make an artifact stale and leave source errors to rebuilding.
    pub fn is_fresh(
        &self,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        environment: Option<&BTreeMap<String, String>>,
    ) -> Result<bool, String> {
        Ok(
            self.matches_request(configuration, dependencies, environment)?
                && inputs_are_current(&self.inputs),
        )
    }

    /// Revalidates a source snapshot after its artifact and request have
    /// already been matched by the graph checker.
    pub fn request_is_current(&self, directory: &Path) -> bool {
        self.compilation_directory == directory
            && super::compiler_identity().is_ok_and(|compiler| self.compiler == compiler)
            && self
                .environment_is_current(self.environment.as_ref())
                .unwrap_or(false)
    }

    /// Finds one changed physical input while validating all other inputs.
    /// A removed file, a new candidate or a changed link resolution needs a
    /// normal recheck. With `known_edit`, the caller has validated every
    /// other input from this snapshot.
    pub fn edited_input(
        &self,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        environment: Option<&BTreeMap<String, String>>,
        known_edit: Option<&Path>,
    ) -> Option<(&Path, String, [u8; 32])> {
        if !self
            .matches_request(configuration, dependencies, environment)
            .ok()?
        {
            return None;
        }
        let edit = if let Some(path) = known_edit {
            self.inputs.iter().find(|input| input.path == path)?
        } else {
            let mut changes = self.inputs.iter().filter(|input| !input.current());
            let edit = changes.next()?;
            if changes.next().is_some() {
                return None;
            }
            edit
        };
        let (resolved, before) = edit.state.as_ref()?;
        if edit.path.canonicalize().ok().as_ref() != Some(resolved) {
            return None;
        }
        let text = std::fs::read_to_string(&edit.path).ok()?;
        let current = digest(text.as_bytes());
        (current != *before).then_some((&edit.path, text, current))
    }

    /// The completed check saw the proposed edit and no other source change.
    pub fn matches_edit(&self, baseline: Self, path: &Path, digest: [u8; 32]) -> bool {
        baseline.with_edit(path, digest).as_ref() == Some(self) && self.observed_inputs_current()
    }

    pub fn with_edit(mut self, path: &Path, digest: [u8; 32]) -> Option<Self> {
        let (_, prior_digest) = self
            .inputs
            .iter_mut()
            .find(|input| input.path == path)?
            .state
            .as_mut()?;
        *prior_digest = digest;
        Some(self)
    }

    /// The files that a check of this snapshot reads, with their digests.
    pub fn files(&self) -> impl Iterator<Item = (&Path, &[u8; 32])> {
        self.inputs.iter().filter_map(|input| {
            let (_, digest) = input.state.as_ref()?;
            Some((input.path.as_path(), digest))
        })
    }

    /// Every recorded file still resolves to the same path and content, and
    /// no candidate that was missing has appeared.
    pub fn inputs_current(&self) -> bool {
        inputs_are_current(&self.inputs)
    }

    pub fn observed_inputs_current(&self) -> bool {
        std::env::current_dir().is_ok_and(|dir| self.request_is_current(&dir))
            && inputs_are_current(&self.inputs)
    }

    pub fn same_sources(&self, other: &Self, edit: Option<(&Path, [u8; 32])>) -> bool {
        self.compiler == other.compiler
            && self.compilation_directory == other.compilation_directory
            && self.environment == other.environment
            && self.observed_environment == other.observed_environment
            && self.inputs.len() == other.inputs.len()
            && self.inputs.iter().zip(&other.inputs).all(|(old, new)| {
                old == new
                    || edit.is_some_and(|(path, digest)| {
                        old.path == path
                            && new.path == path
                            && old
                                .state
                                .as_ref()
                                .zip(new.state.as_ref())
                                .is_some_and(|(old, new)| old.0 == new.0 && new.1 == digest)
                    })
            })
    }

    pub fn inputs_except(&self, path: &Path) -> CheckedSources {
        CheckedSources::from_inputs(self.inputs.iter().filter(|input| input.path != path))
    }

    pub fn matches_request(
        &self,
        configuration: &[u8],
        dependencies: &[[u8; 32]],
        environment: Option<&BTreeMap<String, String>>,
    ) -> Result<bool, String> {
        if self.compilation_directory
            != std::env::current_dir()
                .map_err(|e| format!("cannot inspect compilation directory: {e}"))?
        {
            return Ok(false);
        }
        if self.compiler != super::compiler_identity()?
            || self.configuration != configuration
            || self.dependencies != dependencies
            || self.environment.as_ref() != environment
        {
            return Ok(false);
        }
        self.environment_is_current(environment)
    }

    fn environment_is_current(
        &self,
        environment: Option<&BTreeMap<String, String>>,
    ) -> Result<bool, String> {
        for (key, expected) in &self.observed_environment {
            if read_environment(key, environment)?.as_ref() != expected.as_ref() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Update aliases and dependency slots only after validating the complete
    /// predecessor request, including missing files and observed inputs.
    pub fn rebind_library(
        &mut self,
        previous: (&[u8], &[[u8; 32]]),
        current: (Vec<u8>, Vec<[u8; 32]>),
        environment: Option<&BTreeMap<String, String>>,
    ) -> Option<()> {
        if !self.is_fresh(previous.0, previous.1, environment).ok()? {
            return None;
        }
        (self.configuration, self.dependencies) = current;
        Some(())
    }

    /// Replaces the dependency hashes when the first `published` of them
    /// are unchanged. Returns whether they were.
    pub fn relink_dependencies(&mut self, published: usize, dependencies: &[[u8; 32]]) -> bool {
        if published > dependencies.len()
            || self.dependencies.get(..published) != Some(&dependencies[..published])
        {
            return false;
        }
        self.dependencies = dependencies.to_vec();
        true
    }

    /// Encodes a snapshot for metadata section two.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let mut e = Encoder::new();
        self.encode(&mut e).map_err(|e| e.to_string())?;
        Ok(e.into_bytes())
    }

    /// Decodes an entire snapshot, rejecting unsupported schemas and extra bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut d = Decoder::new(bytes);
        let result = Self::decode(&mut d).map_err(|e| e.to_string())?;
        d.finish().map_err(|e| e.to_string())?;
        Ok(result)
    }
}

fn absolute(current: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        current.join(path)
    }
}

fn alternative_module(path: &Path) -> Option<PathBuf> {
    if path.file_name()? == "mod.rs" {
        let directory = path.parent()?;
        let name = directory.file_name()?;
        Some(directory.parent()?.join(name).with_extension("rs"))
    } else if path.extension().is_some_and(|e| e == "rs") {
        Some(path.with_extension("").join("mod.rs"))
    } else {
        None
    }
}

fn read_environment(
    key: &str,
    environment: Option<&BTreeMap<String, String>>,
) -> Result<Option<String>, String> {
    if let Some(environment) = environment {
        return Ok(environment
            .get(key)
            .cloned()
            .or_else(|| crate::env::inherited_environment().get(key).cloned()));
    }
    crate::env::read_variable(key)
}

fn write_hash(hash: &[u8; 32], e: &mut Encoder) {
    e.write(hash);
}
fn read_hash(d: &mut Decoder<'_>) -> Result<[u8; 32], Error> {
    let mut hash = [0; 32];
    hash.copy_from_slice(d.read(32)?);
    Ok(hash)
}
impl Encode for Snapshot {
    fn encode(&self, e: &mut Encoder) -> Result<(), Error> {
        e.write(MAGIC);
        VERSION.encode(e)?;
        write_hash(&self.compiler, e);
        self.configuration.encode(e)?;
        self.compilation_directory.encode(e)?;
        self.dependencies.len().encode(e)?;
        for hash in &self.dependencies {
            write_hash(hash, e);
        }
        self.environment.is_some().encode(e)?;
        if let Some(environment) = &self.environment {
            environment.len().encode(e)?;
            for (key, value) in environment {
                key.encode(e)?;
                value.encode(e)?;
            }
        }
        self.observed_environment.len().encode(e)?;
        for (key, value) in &self.observed_environment {
            key.encode(e)?;
            value.encode(e)?;
        }
        self.inputs.len().encode(e)?;
        for input in &self.inputs {
            input.path.encode(e)?;
            input.state.is_some().encode(e)?;
            if let Some((resolved, hash)) = &input.state {
                resolved.encode(e)?;
                write_hash(hash, e);
            }
        }
        Ok(())
    }
}
impl Decode for Snapshot {
    fn decode(d: &mut Decoder<'_>) -> Result<Self, Error> {
        if d.read(8)? != MAGIC || u32::decode(d)? != VERSION {
            return Err(Error::new("unsupported freshness snapshot"));
        }
        let compiler = read_hash(d)?;
        let configuration = Vec::<u8>::decode(d)?;
        let compilation_directory = PathBuf::decode(d)?;
        if !compilation_directory.is_absolute() {
            return Err(Error::new("invalid snapshot compilation directory"));
        }
        let mut dependencies = Vec::new();
        for _ in 0..d.length()? {
            dependencies.push(read_hash(d)?);
        }
        let environment = if bool::decode(d)? {
            let mut env = BTreeMap::new();
            for _ in 0..d.length()? {
                let key = String::decode(d)?;
                let value = String::decode(d)?;
                if env.insert(key, value).is_some() {
                    return Err(Error::new("duplicate snapshot environment key"));
                }
            }
            Some(env)
        } else {
            None
        };
        let mut observed_environment = BTreeMap::new();
        for _ in 0..d.length()? {
            let key = String::decode(d)?;
            let value = Option::<String>::decode(d)?;
            if observed_environment.insert(key, value).is_some() {
                return Err(Error::new("duplicate observed environment key"));
            }
        }
        let mut inputs = Vec::new();
        let mut paths = BTreeSet::new();
        for _ in 0..d.length()? {
            let path = PathBuf::decode(d)?;
            if !path.is_absolute() || !paths.insert(path.clone()) {
                return Err(Error::new("invalid snapshot input path"));
            }
            let state = if bool::decode(d)? {
                let resolved = PathBuf::decode(d)?;
                if !resolved.is_absolute() {
                    return Err(Error::new("invalid snapshot source path"));
                }
                Some((resolved, read_hash(d)?))
            } else {
                None
            };
            inputs.push(Input { path, state });
        }
        if inputs.is_empty() {
            return Err(Error::new("snapshot has no source inputs"));
        }
        Ok(Self {
            compiler,
            configuration,
            compilation_directory,
            dependencies,
            environment,
            inputs,
            observed_environment,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{CheckedSources, Input};

    #[test]
    fn a_listed_directory_proves_names_links_and_contents() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-listed"));
        let root = scratch.path().canonicalize().unwrap();
        let actual = root.join("actual");
        let alias = root.join("alias");
        fs::create_dir(&actual).unwrap();
        symlink(&actual, &alias).unwrap();
        let mut inputs: Vec<_> = (0..200)
            .map(|index| {
                let name = format!("m{index}.rs");
                let resolved = actual.join(&name);
                fs::write(&resolved, &name).unwrap();
                Input {
                    path: alias.join(&name),
                    state: Some((resolved, super::digest(name.as_bytes()))),
                }
            })
            .collect();
        let missing = alias.join("m0/mod.rs");
        inputs.push(Input {
            path: missing.clone(),
            state: None,
        });
        inputs.sort();
        let current = || super::inputs_are_current(&inputs);
        for jobs in [1, 8] {
            super::set_jobs(jobs);
            assert!(current());

            let edited = actual.join("m150.rs");
            fs::write(&edited, "edited").unwrap();
            assert!(!current());
            fs::write(&edited, "m150.rs").unwrap();
            assert!(current());

            fs::create_dir(actual.join("m0")).unwrap();
            assert!(current());
            fs::write(&missing, "").unwrap();
            assert!(!current());
            fs::remove_dir_all(actual.join("m0")).unwrap();

            // Equal bytes under another name or behind a link resolve to a
            // different file.
            let renamed = actual.join("M7.rs");
            fs::rename(actual.join("m7.rs"), &renamed).unwrap();
            assert!(!current());
            fs::rename(&renamed, actual.join("m7.rs")).unwrap();
            assert!(current());
            let outside = root.join("m9.rs");
            fs::rename(actual.join("m9.rs"), &outside).unwrap();
            symlink(&outside, actual.join("m9.rs")).unwrap();
            assert!(!current());
            fs::remove_file(actual.join("m9.rs")).unwrap();
            fs::rename(&outside, actual.join("m9.rs")).unwrap();

            let moved = root.join("moved");
            fs::rename(&actual, &moved).unwrap();
            fs::remove_file(&alias).unwrap();
            symlink(&moved, &alias).unwrap();
            assert!(!current());
            fs::remove_file(&alias).unwrap();
            symlink(&actual, &alias).unwrap();
            fs::rename(&moved, &actual).unwrap();
            assert!(current());
        }
        super::set_jobs(1);
    }

    #[test]
    fn files_under_an_alias_share_a_parent_proof() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-source-alias"));
        let root = scratch.path().canonicalize().unwrap();
        let actual = root.join("actual");
        let alternate = root.join("alternate");
        let alias = root.join("alias");
        fs::create_dir(&actual).unwrap();
        fs::create_dir(&alternate).unwrap();
        symlink(&actual, &alias).unwrap();
        let inputs = ["a.rs", "b.rs"].map(|name| {
            let resolved = actual.join(name);
            let source = b"pub fn value() {}";
            fs::write(&resolved, source).unwrap();
            fs::hard_link(&resolved, alternate.join(name)).unwrap();
            Input {
                path: alias.join(name),
                state: Some((resolved, super::digest(source))),
            }
        });
        std::thread::sleep(std::time::Duration::from_secs(2));
        let checked = CheckedSources::from_inputs(inputs.iter());
        assert_eq!(checked.alias_parents.len(), 1);
        assert_eq!(checked.files.len(), 2);
        assert!(checked.is_current());

        fs::remove_file(&alias).unwrap();
        symlink(&alternate, &alias).unwrap();
        assert!(!checked.is_current());
    }

    #[test]
    fn missing_module_proof_falls_back_after_directory_changes() {
        let scratch =
            crate::scratch::Scratch::new(std::env::temp_dir().join("flux-missing-module"));
        let root = scratch.path().canonicalize().unwrap();
        let module = root.join("child/mod.rs");
        let another = root.join("another.rs");
        let inputs = [&module, &another].map(|path| Input {
            path: path.clone(),
            state: None,
        });
        // The proof requires the directory's change time to be settled.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let checked = CheckedSources::from_inputs(inputs.iter());
        let mut missing = checked
            .directories
            .iter()
            .filter_map(|directory| directory.missing.as_ref());
        assert_eq!(missing.next().unwrap().paths.len(), 2);
        assert!(missing.next().is_none());
        assert!(checked.is_current());

        std::fs::write(root.join("other.txt"), "unrelated").unwrap();
        assert!(checked.is_current());
        std::fs::create_dir(root.join("child")).unwrap();
        assert!(checked.is_current());
        std::fs::write(&module, "pub fn added() {}").unwrap();
        assert!(!checked.is_current());
    }
}
