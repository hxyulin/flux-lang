//! The filesystem reads of the package planner.

use crate::flib::executable::Stamp;
use crate::flib::freshness::regular_parents;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

thread_local! {
    static READS: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Trace {
    files: BTreeMap<PathBuf, Observation>,
    incomplete: bool,
}

pub(super) struct Inputs {
    files: Vec<(PathBuf, Observation)>,
    canonical_parents: Vec<CanonicalParent>,
    incomplete: bool,
    /// Files that changed later may have changed while they were read.
    settled_before: Option<std::time::SystemTime>,
}

/// A read that a later process can repeat and compare.
#[derive(Deserialize, Serialize)]
pub(super) struct StoredInput {
    /// The contents, or `None` for a path that could not be read.
    contents: Option<Option<[u8; 32]>>,
    kind: Option<(bool, bool, bool)>,
    canonical: Option<Option<PathBuf>>,
}

impl StoredInput {
    pub(super) fn matches(&self, path: &Path) -> bool {
        self.contents.is_none_or(|old| contents(path) == old)
            && (self.kind).is_none_or(|old| old == kind(std::fs::metadata(path).ok().as_ref()))
            && (self.canonical.as_ref()).is_none_or(|old| path.canonicalize().ok() == *old)
    }
}

/// Hashes a file, or the names and kinds of a directory's entries.
fn contents(path: &Path) -> Option<[u8; 32]> {
    if !std::fs::metadata(path).ok()?.is_dir() {
        return Some(blake3::hash(&std::fs::read(path).ok()?).into());
    }
    let mut entries = std::fs::read_dir(path)
        .ok()?
        .map(|entry| {
            let entry = entry?;
            let kind = entry.file_type()?;
            Ok((entry.file_name(), kind.is_dir(), kind.is_symlink()))
        })
        .collect::<std::io::Result<Vec<_>>>()
        .ok()?;
    entries.sort_unstable();
    let mut hash = blake3::Hasher::new_derive_key("flux package plan directory");
    for (name, directory, symlink) in entries {
        let name = name.as_encoded_bytes();
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update(&[u8::from(directory), u8::from(symlink)]);
    }
    Some(hash.finalize().into())
}

struct CanonicalParent {
    path: PathBuf,
    stamp: Stamp,
    settled: bool,
}

fn directory_stamp(path: &Path) -> Option<Stamp> {
    let directory = std::fs::symlink_metadata(path).ok()?;
    directory.is_dir().then(|| Stamp::of(&directory))
}

#[derive(Default)]
struct Observation {
    stamp: Option<Option<Stamp>>,
    kind: Option<(bool, bool, bool)>,
    missing: bool,
    canonical: Option<Option<PathBuf>>,
    direct: bool,
    guards_missing: bool,
}

impl Inputs {
    /// The reads with hashes of what they returned. `None` if a read cannot
    /// be repeated, or if a file may have changed since the planner read it.
    pub(super) fn store(&self) -> Option<Vec<(PathBuf, StoredInput)>> {
        let settled_before = self.settled_before.filter(|_| cfg!(unix))?;
        if self.incomplete {
            return None;
        }
        self.files
            .iter()
            .map(|(path, input)| {
                let contents = match input.stamp {
                    None => None,
                    Some(before) => {
                        let contents = contents(path);
                        if before.is_some() != contents.is_some()
                            || before.is_some_and(|stamp| !stamp.changed_before(settled_before))
                            || stamp(path) != before
                        {
                            return None;
                        }
                        Some(contents)
                    }
                };
                let canonical = if input.direct {
                    Some(Some(path.clone()))
                } else {
                    input.canonical.clone()
                };
                let stored = StoredInput {
                    contents,
                    kind: input.kind,
                    canonical,
                };
                Some((path.clone(), stored))
            })
            .collect()
    }

    pub(super) fn current(&mut self, jobs: Option<usize>) -> bool {
        if !cfg!(unix) || self.incomplete {
            return false;
        }
        let check =
            |files: &[(PathBuf, Observation)]| files.iter().all(|(path, old)| old.is_current(path));
        const MIN_FILES_PER_WORKER: usize = 64;
        if self.files.len() < 2 * MIN_FILES_PER_WORKER {
            return check(&self.files) && self.canonical_is_current();
        }
        let jobs =
            jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
        let workers = jobs
            .min(self.files.len() / MIN_FILES_PER_WORKER)
            .clamp(1, 4);
        std::thread::scope(|scope| {
            let mut chunks = self.files.chunks(self.files.len().div_ceil(workers));
            let first = chunks.next().expect("plan has observed paths");
            let helpers: Vec<_> = chunks
                .map(|chunk| scope.spawn(move || check(chunk)))
                .collect();
            let mut current = check(first);
            for helper in helpers {
                current &= helper.join().expect("plan input validation panicked");
            }
            current
        }) && self.canonical_is_current()
    }

    fn canonical_is_current(&mut self) -> bool {
        // Check after reading the leaves. An entry can acquire a new
        // canonical spelling even if a case-only rename preserves its inode.
        let changed: Vec<_> = self
            .canonical_parents
            .iter()
            .enumerate()
            .filter_map(|(index, parent)| {
                let observed = directory_stamp(&parent.path);
                if parent.settled && Some(parent.stamp) == observed {
                    return None;
                }
                let settled = observed.is_some_and(|stamp| stamp.settled());
                Some((index, observed, settled))
            })
            .collect();
        if changed.is_empty() {
            return true;
        }
        for (path, _) in self
            .files
            .iter()
            .filter(|(_, observation)| observation.direct)
        {
            let affected = changed
                .iter()
                .any(|&(index, _, _)| path.starts_with(&self.canonical_parents[index].path));
            if affected && path.canonicalize().ok().as_ref() != Some(path) {
                return false;
            }
        }
        // Restore a shortcut after all affected canonical paths matched
        // across a settled directory observation.
        for (index, observed, settled) in changed {
            let parent = &mut self.canonical_parents[index];
            if let Some(stamp) = observed
                && settled
                && directory_stamp(&parent.path) == Some(stamp)
            {
                parent.stamp = stamp;
                parent.settled = true;
            }
        }
        true
    }
}

impl Observation {
    fn is_current(&self, path: &Path) -> bool {
        if self.stamp.is_some() || self.kind.is_some() || self.direct {
            let metadata = if self.direct || self.guards_missing {
                std::fs::symlink_metadata(path).ok()
            } else {
                std::fs::metadata(path).ok()
            };
            if self.guards_missing && !metadata.as_ref().is_some_and(std::fs::Metadata::is_dir) {
                return false;
            }
            if self.direct
                && !metadata
                    .as_ref()
                    .is_some_and(|entry| entry.is_file() || entry.is_dir())
            {
                return false;
            }
            if !self.stamp.is_none_or(|old| {
                old.is_none_or(|stamp| stamp.settled()) && old == metadata.as_ref().map(Stamp::of)
            }) || !self.kind.is_none_or(|old| old == kind(metadata.as_ref()))
            {
                return false;
            }
        }
        self.direct
            || self
                .canonical
                .as_ref()
                .is_none_or(|old| path.canonicalize().ok() == *old)
    }
}

fn group_missing(
    files: &mut BTreeMap<PathBuf, Observation>,
    settled_before: std::time::SystemTime,
) {
    let covered: Vec<_> = files
        .iter()
        .filter_map(|(path, observation)| {
            if !observation.missing
                || observation.stamp.is_some()
                || observation.canonical.is_some()
                || !path.is_absolute()
                || path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            {
                return None;
            }
            let parent = path.parent()?;
            let stamp = files.get(parent)?.stamp.flatten()?;
            if !stamp.changed_before(settled_before) {
                return None;
            }
            let child = parent.join(path.file_name()?);
            let missing = std::fs::symlink_metadata(child)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            // An existing content stamp already invalidates the plan when
            // this directory changes. Confirm the directory after the leaf.
            (missing && directory_stamp(parent) == Some(stamp)).then(|| path.clone())
        })
        .collect();
    for path in covered {
        files.remove(&path);
        files
            .get_mut(path.parent().unwrap())
            .expect("observed parent directory")
            .guards_missing = true;
    }
}

pub(super) fn trace<T>(f: impl FnOnce() -> T) -> (T, Inputs) {
    READS.with(|slot| *slot.borrow_mut() = Some(Trace::default()));
    let settled_before =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(2));
    let result = f();
    let mut trace = READS.with(|slot| slot.borrow_mut().take().expect("active plan read trace"));
    if let Some(settled_before) = settled_before {
        group_missing(&mut trace.files, settled_before);
    }
    let mut canonical_parents = BTreeMap::new();
    for (path, observation) in &mut trace.files {
        if observation.canonical.as_ref().and_then(Option::as_deref) == Some(path.as_path())
            && direct_path(path, &mut canonical_parents)
        {
            observation.direct = true;
            observation.canonical = None;
        }
    }
    (
        result,
        Inputs {
            files: trace.files.into_iter().collect(),
            canonical_parents: canonical_parents
                .into_iter()
                .map(|(path, stamp)| CanonicalParent {
                    path,
                    stamp,
                    settled: settled_before.is_some_and(|before| stamp.changed_before(before)),
                })
                .collect(),
            incomplete: trace.incomplete,
            settled_before,
        },
    )
}

fn direct_path(path: &Path, parents: &mut BTreeMap<PathBuf, Stamp>) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        || !std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_file() || entry.is_dir())
    {
        return false;
    }
    let Some(visited) = regular_parents(path, parents) else {
        return false;
    };
    parents.extend(visited);
    true
}

pub(super) fn untracked_read() {
    READS.with(|slot| {
        if let Some(reads) = &mut *slot.borrow_mut() {
            reads.incomplete = true;
        }
    });
}

fn stamp(path: &Path) -> Option<Stamp> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| Stamp::of(&metadata))
}

pub(crate) fn file_contents(path: &Path) {
    READS.with(|slot| {
        if let Some(reads) = &mut *slot.borrow_mut() {
            reads
                .files
                .entry(path.to_owned())
                .or_default()
                .stamp
                .get_or_insert_with(|| stamp(path));
        }
    });
}

fn kind(metadata: Option<&std::fs::Metadata>) -> (bool, bool, bool) {
    metadata.map_or((false, false, false), |meta| {
        (true, meta.is_file(), meta.is_dir())
    })
}

fn observed_kind(path: &Path) -> (bool, bool, bool) {
    let metadata = std::fs::metadata(path);
    let result = kind(metadata.as_ref().ok());
    READS.with(|slot| {
        if let Some(reads) = &mut *slot.borrow_mut() {
            let observation = reads.files.entry(path.to_owned()).or_default();
            observation.missing = (observation.kind.is_none() || observation.missing)
                && metadata
                    .as_ref()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            let first = observation.kind.get_or_insert(result);
            reads.incomplete |= *first != result;
        }
    });
    result
}

pub(super) fn exists(path: &Path) -> bool {
    observed_kind(path).0
}

pub(crate) fn is_file(path: &Path) -> bool {
    observed_kind(path).1
}

pub(crate) fn is_dir(path: &Path) -> bool {
    observed_kind(path).2
}

pub(super) fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let result = path.canonicalize();
    READS.with(|slot| {
        if let Some(reads) = &mut *slot.borrow_mut() {
            let first = reads
                .files
                .entry(path.to_owned())
                .or_default()
                .canonical
                .get_or_insert_with(|| result.as_ref().ok().cloned());
            reads.incomplete |= first.as_ref() != result.as_ref().ok();
        }
    });
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::{canonical, file_contents, is_file, trace};

    #[test]
    fn settled_directory_contents_cover_missing_children() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-plan-missing"));
        let root = scratch.path().canonicalize().unwrap();
        let package = root.join("package");
        let missing = package.join("Cargo.toml");
        let dangling = package.join("build.rs");
        let target = root.join("script.rs");
        std::fs::create_dir(&package).unwrap();
        std::os::unix::fs::symlink(&target, &dangling).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2100));

        let (_, mut inputs) = trace(|| {
            file_contents(&package);
            assert_eq!(std::fs::read_dir(&package).unwrap().count(), 1);
            assert!(!is_file(&missing));
            assert!(!is_file(&dangling));
        });
        assert_eq!(inputs.files.len(), 2);
        assert_eq!(inputs.files[0].0, package);
        assert!(inputs.files[0].1.guards_missing);
        assert_eq!(inputs.files[1].0, dangling);
        assert!(inputs.current(None));

        std::fs::write(&target, "fn main() {}\n").unwrap();
        assert!(!inputs.current(None));
        std::fs::remove_file(&target).unwrap();
        assert!(inputs.current(None));

        std::fs::write(&missing, "[workspace]\n").unwrap();
        assert!(!inputs.current(None));
    }

    #[test]
    fn direct_path_proof_rejects_renamed_and_replaced_parents() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-plan-proof"));
        let root = scratch.path().canonicalize().unwrap();
        let package = root.join("package");
        let moved = root.join("moved");
        let manifest = package.join("Cargo.toml");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(&manifest, "[workspace]\n").unwrap();
        let (resolved, mut inputs) = trace(|| canonical(&manifest).unwrap());
        assert_eq!(resolved, manifest);
        assert!(inputs.files[0].1.direct);
        assert!(inputs.current(None));

        let uppercase = root.join("Package");
        std::fs::rename(&package, &uppercase).unwrap();
        assert!(!inputs.current(None));
        std::fs::rename(&uppercase, &package).unwrap();
        assert!(inputs.current(None));

        std::fs::rename(&package, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &package).unwrap();
        assert_eq!(manifest.canonicalize().unwrap(), moved.join("Cargo.toml"));
        assert!(!inputs.current(None));
    }
}
