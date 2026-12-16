//! Executable freshness records, using the compiler's observed input snapshots.
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::hex_bytes::HexBytes;
use flux_metadata::flib;
use flux_metadata::flib::executable::Stamp;
use flux_metadata::flib::freshness::Snapshot;
use flux_metadata::flib::observation::{Moment, Observed};

#[cfg(unix)]
mod parallel_hash;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod native_split;

pub(crate) fn native_root_enabled() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && std::env::var_os("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT").is_some()
}

pub(crate) fn early_root_split() -> bool {
    native_root_enabled()
        && crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT").is_some()
        && std::env::var_os("FLUX_EXPERIMENT_EARLY_ROOT_SPLIT").is_some()
}

pub fn native_split_enabled() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::session::daemon_serving() && native_split::enabled()
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

const MAX_DIGESTS: usize = 512;
static DIGESTS: LazyLock<Mutex<HashMap<Stamp, [u8; 32]>>> = LazyLock::new(Mutex::default);

pub(crate) fn clear_cache() {
    DIGESTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    #[cfg(target_os = "macos")]
    parallel_hash::clear_cache();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_split::clear_cache();
}

/// Threads that read and hash one artifact within the job's worker limit.
fn artifact_workers() -> usize {
    flux_codegen::workers::limit().get().min(8)
}

/// Identifies an object's bytes from a completed read or the selected builtins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageObjectRevision {
    Digest([u8; 32]),
    Builtins([u8; 32]),
    Archive(Stamp, usize),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    DependencyGraph([u8; 32], usize),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Specializations([u8; 32], usize),
}

pub(crate) fn reuse_jit_blocks() -> bool {
    cfg!(target_os = "macos")
        && crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_JIT_CLONE_IMAGE").is_some()
        && std::env::var_os("FLUX_EXPERIMENT_JIT_PARALLEL_DIGEST").is_some()
}

#[cfg(target_os = "macos")]
pub(crate) fn reuse_unchanged_image_objects() -> bool {
    reuse_jit_blocks()
        && std::env::var_os("FLUX_EXPERIMENT_SPARSE_JIT_RELINK").is_some()
        && std::env::var_os("FLUX_EXPERIMENT_REUSE_STAGED_ARCHIVE").is_some()
        && std::env::var_os("FLUX_EXPERIMENT_EARLY_ARCHIVE_METADATA").is_some()
}

#[cfg(target_os = "macos")]
pub(crate) struct ImagePatch<'a> {
    pub output: &'a Path,
    pub digest: [u8; 32],
    pub prefix: &'a [ImageObjectRevision],
    pub object_count: usize,
    pub range: std::ops::Range<usize>,
    pub image: &'a flux_codegen::jit::Image<'a>,
    pub revisions: &'a [Option<ImageObjectRevision>],
}

#[cfg(target_os = "macos")]
pub(crate) fn patch_jit_image(patch: ImagePatch<'_>, timings: bool) -> Option<[u8; 32]> {
    parallel_hash::patch_image(patch, artifact_workers(), timings)
}

pub(crate) fn write_jit_image(
    image: &flux_codegen::jit::Image<'_>,
    output: &Path,
    timings: bool,
    _revisions: Option<&[Option<ImageObjectRevision>]>,
) -> Result<Option<[u8; 32]>, String> {
    #[cfg(unix)]
    if std::env::var_os("FLUX_EXPERIMENT_JIT_PARALLEL_DIGEST").is_some() {
        return parallel_hash::write_image(image, output, artifact_workers(), timings, _revisions);
    }
    image.write(output)?;
    Ok(None)
}

#[derive(Deserialize, Serialize)]
struct Record {
    version: u32,
    output: [u8; 32],
    snapshot: Option<HexBytes>,
    semantic: [u8; 32],
    native: NativeInputs,
    #[serde(default)]
    relink: Option<Relink>,
    #[serde(default)]
    demand: Option<DemandObjects>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum NativeInputs {
    Linked(crate::native_link::Snapshot),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    NativeSplit(native_split::Published),
    /// The image stores the native request and resolves it when executed.
    Image {
        interpreter: PathBuf,
        request: crate::native_link::Request,
    },
}

impl NativeInputs {
    fn is_fresh(&self) -> bool {
        match self {
            Self::Linked(snapshot) => snapshot.matches_request_files(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::NativeSplit(published) => published.current(),
            Self::Image { interpreter, .. } => {
                std::env::current_exe().is_ok_and(|current| current == *interpreter)
            }
        }
    }

    fn matches_request(&self, native: &flux_codegen::NativeLink) -> bool {
        match self {
            Self::Linked(snapshot) => snapshot.matches_request(native),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::NativeSplit(published) => published.matches(native),
            Self::Image { request, .. } => *request == crate::native_link::Request::from(native),
        }
    }
}

/// What linking an executable again needs when only its dependencies' code
/// changed: its own objects stay valid while their interfaces stay the same.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Relink {
    /// The executable's own objects.
    pub(crate) objects: Vec<crate::backend_units::ObjectFile>,
    /// Dependency artifacts whose objects the link reads, in link order.
    pub dependencies: Vec<PathBuf>,
    /// The crate graph's native libraries, as name and kind.
    pub(crate) libraries: Vec<(String, u8)>,
    /// Hash of the global symbols the dependency objects define and need.
    pub(crate) symbols: [u8; 32],
    /// Digest of the kept object of shared instances that the link reads.
    #[serde(default)]
    pub(crate) shared: Option<[u8; 32]>,
}

/// Backend files from resolving an executable's dependency specializations.
#[derive(Deserialize, Serialize)]
pub(crate) struct DemandObjects {
    pub inputs: [u8; 32],
    pub probe: Vec<crate::backend_units::ObjectFile>,
    pub linked: Option<([u8; 32], Vec<crate::backend_units::ObjectFile>)>,
    #[serde(default)]
    pub specialization: Option<DemandSpecializationProof>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DemandSpecializationProof {
    pub inputs: [u8; 32],
    pub dependencies: [u8; 32],
    pub probe: [u8; 32],
    pub symbols: [u8; 32],
    pub native: crate::native_link::Request,
    pub graph: [u8; 32],
    pub payload: [u8; 32],
}

pub(crate) struct DemandCandidate {
    pub snapshot: Snapshot,
    pub objects: DemandObjects,
    native: NativeInputs,
}

impl DemandCandidate {
    pub(crate) fn linked_inputs(&self) -> Option<&crate::native_link::Snapshot> {
        if let NativeInputs::Linked(snapshot) = &self.native {
            Some(snapshot)
        } else {
            None
        }
    }
}

/// The executable still has the source and dependency interfaces that
/// were used to compile its objects. Its dependencies can have new objects.
pub(crate) fn reusable_demand_objects(
    output: &Path,
    configuration: &[u8],
    published: usize,
    dependencies: &[[u8; 32]],
    environment: Option<&BTreeMap<String, String>>,
) -> Option<DemandCandidate> {
    let record = read(output)?;
    let demand = record.demand?;
    let mut snapshot = Snapshot::from_bytes(&record.snapshot?.0).ok()?;
    (snapshot.relink_dependencies(published, dependencies)
        && snapshot
            .is_fresh(configuration, dependencies, environment)
            .ok()?)
    .then_some(DemandCandidate {
        snapshot,
        objects: demand,
        native: record.native,
    })
}

pub(crate) fn recorded_relink(output: &Path) -> Option<Relink> {
    read(output)?.relink
}

/// Only a candidate for the dependency code. It gives no authority to
/// reuse the executable's objects after its source or its imports changed.
pub(crate) fn recorded_specializations(output: &Path) -> Option<DemandSpecializationProof> {
    read(output)?.demand?.specialization
}

/// Reads a relink's own objects without changing link order or trusting the
/// path of an object whose bytes differ from the previous compilation.
pub(crate) fn read_relink_objects(
    files: &[crate::backend_units::ObjectFile],
) -> Option<Vec<Vec<u8>>> {
    let reuse_digest = crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_RELINK_OBJECT_DIGESTS").is_some();
    let read = |files: &[crate::backend_units::ObjectFile]| {
        files
            .iter()
            .map(|(path, hash)| read_relink_object(path, hash, reuse_digest))
            .collect::<Option<Vec<_>>>()
    };
    let workers = artifact_workers().min(files.len());
    if workers < 2 {
        return read(files);
    }
    let mut groups = files.chunks(files.len().div_ceil(workers));
    let first = groups.next().expect("there is a group of files");
    std::thread::scope(|scope| {
        let helpers = groups
            .map(|group| std::thread::Builder::new().spawn_scoped(scope, move || read(group)))
            .collect::<std::io::Result<Vec<_>>>()?;
        let mut objects = read(first);
        for helper in helpers {
            let group = helper.join().expect("object reader panicked");
            objects = objects.zip(group).map(|(mut objects, group)| {
                objects.extend(group);
                objects
            });
        }
        Ok::<_, std::io::Error>(objects)
    })
    .unwrap_or_else(|_| read(files))
}

fn read_relink_object(path: &Path, expected: &[u8; 32], reuse_digest: bool) -> Option<Vec<u8>> {
    if !reuse_digest {
        let bytes = std::fs::read(path).ok()?;
        return (blake3::hash(&bytes).as_bytes() == expected).then_some(bytes);
    }
    let mut input = File::open(path).ok()?;
    let stamp = digest_stamp(&input);
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).ok()?;

    // Check the descriptor used for the read so a write during the read can't
    // validate the new bytes with a digest of the old bytes.
    let digest = stamp
        .filter(|stamp| {
            input
                .metadata()
                .is_ok_and(|metadata| Stamp::of(&metadata) == *stamp)
        })
        .and_then(cached_digest)
        .unwrap_or_else(|| {
            let digest = blake3::hash(&bytes).into();
            remember_digest(&input, stamp, digest);
            digest
        });
    (&digest == expected).then_some(bytes)
}

fn path(output: &Path) -> PathBuf {
    let mut path = output.as_os_str().to_owned();
    path.push(".fresh.json");
    PathBuf::from(path)
}

pub(crate) fn record(
    output: &Path,
    output_digest: Option<[u8; 32]>,
    snapshot: Option<&Snapshot>,
    semantic: [u8; 32],
    native: Option<NativeInputs>,
    relink: Option<Relink>,
    demand: Option<DemandObjects>,
) -> Result<(), String> {
    let Some(native) = native else {
        // An untracked link must not inherit an older tracked result.
        match std::fs::remove_file(path(output)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        return Ok(());
    };
    let record = Record {
        version: 3,
        output: match output_digest {
            Some(digest) => digest,
            None => hash_file(output)?,
        },
        snapshot: snapshot
            .map(|snapshot| snapshot.to_bytes().map(HexBytes))
            .transpose()?,
        semantic,
        native,
        relink,
        demand,
    };
    // Every reuse checks the current inputs and artifact. An interrupted
    // write can lose this record without invalidating the executable.
    flib::write_cache(
        &path(output),
        &serde_json::to_vec(&record).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn read(output: &Path) -> Option<Record> {
    let bytes = std::fs::read(path(output)).ok()?;
    let record: Record = serde_json::from_slice(&bytes).ok()?;
    (record.version == 3).then_some(record)
}

/// Advances the source snapshot after the caller has checked an unreachable
/// addition and verified the dependency graph. The existing executable must
/// have been built from the checked prefix with these same build inputs.
pub fn refresh_checked_addition(
    output: &Path,
    prefix: &Snapshot,
    (path_to_edit, digest): (&Path, [u8; 32]),
    configuration: &[u8],
    dependencies: &[[u8; 32]],
    environment: Option<&BTreeMap<String, String>>,
) -> Result<bool, String> {
    let Some(mut record) = read(output) else {
        return Ok(false);
    };
    let Some(snapshot) = record
        .snapshot
        .as_ref()
        .and_then(|bytes| Snapshot::from_bytes(&bytes.0).ok())
    else {
        return Ok(false);
    };
    if !prefix.same_sources(&snapshot, None) {
        return Ok(false);
    }
    let Some(snapshot) = snapshot.with_edit(path_to_edit, digest) else {
        return Ok(false);
    };
    if !snapshot.is_fresh(configuration, dependencies, environment)?
        || !record.native.is_fresh()
        || hash_file(output).ok() != Some(record.output)
    {
        return Ok(false);
    }
    record.snapshot = Some(HexBytes(snapshot.to_bytes()?));
    // The probe and executable objects were compiled from the old snapshot.
    record.demand = None;
    flib::write_cache(
        &path(output),
        &serde_json::to_vec(&record).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    Ok(true)
}

/// The sources and the link that the record of an executable names.
pub(crate) fn recorded(output: &Path) -> Option<(Snapshot, Option<flux_codegen::NativeLink>)> {
    let record = read(output)?;
    let snapshot = Snapshot::from_bytes(&record.snapshot?.0).ok()?;
    let link = match &record.native {
        NativeInputs::Linked(native) => Some(native.link()),
        _ => None,
    };
    Some((snapshot, link))
}

/// Checks the snapshot and makes its verified executable available at `output`.
pub fn ensure_fresh(
    output: &Path,
    configuration: &[u8],
    dependencies: &[[u8; 32]],
    environment: Option<&BTreeMap<String, String>>,
) -> Result<bool, String> {
    ensure_fresh_revision(output, configuration, dependencies, environment, None)
}

pub fn ensure_fresh_revision(
    output: &Path,
    configuration: &[u8],
    dependencies: &[[u8; 32]],
    environment: Option<&BTreeMap<String, String>>,
    expected: Option<[u8; 32]>,
) -> Result<bool, String> {
    crate::read_ahead::note(crate::read_ahead::Artifact::Executable, output);
    let Some(record) = flib::time("executable freshness record read", || read(output)) else {
        return Ok(false);
    };
    if expected.is_some_and(|hash| record.semantic != hash) {
        return Ok(false);
    }
    let Some(bytes) = &record.snapshot else {
        return Ok(false);
    };
    let Ok(snapshot) = Snapshot::from_bytes(&bytes.0) else {
        return Ok(false);
    };
    if !flib::time("executable source validation", || {
        snapshot.is_fresh(configuration, dependencies, environment)
    })? {
        return Ok(false);
    }
    if !flib::time("executable native input validation", || {
        record.native.is_fresh()
    }) {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    if matches!(record.native, NativeInputs::Image { .. })
        && parallel_hash::restore_image(output, &record.output)
    {
        return Ok(true);
    }
    Ok(flib::time("executable output validation", || {
        hash_file(output).ok() == Some(record.output)
    }))
}

pub struct RelinkCandidate {
    pub snapshot: Snapshot,
    pub relink: Relink,
    pub(crate) native: NativeInputs,
    pub(crate) digest: [u8; 32],
}

/// The snapshot and relink inputs of an executable whose sources,
/// configuration and published dependency hashes are unchanged, while some
/// dependency contents differ. The first `published` dependency hashes are
/// the ones the executable's own objects depend on; the rest name dependency
/// contents. The returned snapshot names the current contents.
pub fn relinkable(
    output: &Path,
    configuration: &[u8],
    dependencies: &[[u8; 32]],
    published: usize,
    environment: Option<&BTreeMap<String, String>>,
) -> Result<Option<RelinkCandidate>, String> {
    let Some(Record {
        output: digest,
        snapshot: Some(bytes),
        relink: Some(relink),
        native,
        ..
    }) = read(output)
    else {
        return Ok(None);
    };
    let Ok(mut snapshot) = Snapshot::from_bytes(&bytes.0) else {
        return Ok(None);
    };
    if !snapshot.relink_dependencies(published, dependencies)
        || !snapshot.is_fresh(configuration, dependencies, environment)?
    {
        return Ok(None);
    }
    Ok(Some(RelinkCandidate {
        snapshot,
        relink,
        native,
        digest,
    }))
}

/// Called only after current macro expansion and HIR diagnostics have completed.
pub(crate) fn is_semantically_fresh(
    output: &Path,
    semantic: [u8; 32],
    native: &flux_codegen::NativeLink,
) -> bool {
    read(output).is_some_and(|record| {
        record.semantic == semantic
            && record.native.matches_request(native)
            && record.native.is_fresh()
            && hash_file(output).ok() == Some(record.output)
    })
}

/// Stream large objects rather than allocating a buffer the size of the executable.
pub fn hash_file(path: &Path) -> Result<[u8; 32], String> {
    hash_file_with_workers(path, artifact_workers())
}

/// Hashes a settled file now so that a check of this process finds its digest.
pub(crate) fn read_ahead(path: &Path, workers: usize) {
    let _ = hash_file_with_workers(path, workers.clamp(1, 8));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn hash_split_library(path: &Path) -> Result<[u8; 32], String> {
    hash_file_with_workers(path, flux_codegen::workers::limit().get().min(8))
}

fn hash_file_with_workers(path: &Path, _workers: usize) -> Result<[u8; 32], String> {
    let mut input = File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    static OBSERVED: Observed<[u8; 32]> = Observed::new();
    // Host preparation verifies the same executable and native inputs on
    // each request. Reuse only a digest computed from the settled file, or
    // one that this request computed.
    let stamp = digest_stamp(&input);
    if let Some(digest) = stamp.and_then(cached_digest) {
        return Ok(digest);
    }
    let moment = file_stamp(&input).and_then(Moment::of);
    if let Some(digest) = moment.and_then(|moment| OBSERVED.get(moment)) {
        return Ok(digest);
    }
    let read_error = |error| format!("cannot read {}: {error}", path.display());
    #[cfg(unix)]
    let digest = parallel_hash::try_hash(&input, _workers).map_err(read_error)?;
    #[cfg(not(unix))]
    let digest = None::<blake3::Hash>;
    let digest = match digest {
        Some(digest) => digest.into(),
        None => {
            let mut hash = blake3::Hasher::new();
            let mut buffer = [0; 64 * 1024];
            loop {
                let count = input.read(&mut buffer).map_err(read_error)?;
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
            }
            hash.finalize().into()
        }
    };
    remember_digest(&input, stamp, digest);
    if let Some(moment) = moment.filter(|moment| file_stamp(&input) == Some(moment.stamp())) {
        OBSERVED.insert(moment, digest);
    }
    Ok(digest)
}

fn file_stamp(input: &File) -> Option<Stamp> {
    let metadata = input.metadata().ok()?;
    (metadata.is_file() && metadata.len() >= 4096).then(|| Stamp::of(&metadata))
}

fn digest_stamp(input: &File) -> Option<Stamp> {
    file_stamp(input).filter(Stamp::settled)
}

fn cached_digest(stamp: Stamp) -> Option<[u8; 32]> {
    DIGESTS
        .lock()
        .expect("artifact digest cache poisoned")
        .get(&stamp)
        .copied()
}

fn remember_digest(input: &File, stamp: Option<Stamp>, digest: [u8; 32]) {
    if let Some(stamp) = stamp
        && input
            .metadata()
            .is_ok_and(|metadata| Stamp::of(&metadata) == stamp)
    {
        let mut entries = DIGESTS.lock().expect("artifact digest cache poisoned");
        if entries.len() >= MAX_DIGESTS {
            entries.clear();
        }
        entries.insert(stamp, digest);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn relink_rejects_an_object_changed_after_its_digest_was_cached() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-relink-object"));
        let path = scratch.path().join("object");
        let mut bytes = vec![42; 4096];
        let expected = blake3::hash(&bytes).into();
        std::fs::write(&path, &bytes).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));

        let stamp = digest_stamp(&File::open(&path).unwrap()).unwrap();
        assert_eq!(
            read_relink_object(&path, &expected, true).as_deref(),
            Some(bytes.as_slice())
        );
        assert_eq!(cached_digest(stamp), Some(expected));

        bytes[1] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_relink_object(&path, &expected, true), None);
    }
}
