//! Reuses the symbol check for settled dependency archives across relinks.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::artifact_cache::{self, Relink};
use crate::backend_units::ObjectFile;
use flux_metadata::flib;
use flux_metadata::flib::executable::Stamp;

use super::dependency_symbols;

static LAST: Mutex<Option<CheckedSymbols>> = Mutex::new(None);

pub(super) fn clear_cache() {
    *LAST.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

type ArchiveBytes = (Vec<u8>, Option<Stamp>);

/// Immutable object inputs read while a library rebuilds.
pub struct PrefetchedRelink {
    executable: Option<ExecutableObjects>,
    archives: BTreeMap<PathBuf, (Vec<u8>, Stamp)>,
}

struct ExecutableObjects {
    inputs: Vec<ObjectFile>,
    stamps: Vec<Stamp>,
    bytes: Vec<Vec<u8>>,
}

impl PrefetchedRelink {
    pub fn read(output: &Path, published: &HashSet<&Path>) -> Option<Self> {
        const MAX_BYTES: usize = 192 * 1024 * 1024;
        let relink = artifact_cache::recorded_relink(output)?;
        let mut remaining = MAX_BYTES;
        let executable = (|| {
            let mut size = 0usize;
            let stamps = relink
                .objects
                .iter()
                .map(|(path, _)| {
                    let metadata = std::fs::symlink_metadata(path).ok()?;
                    let stamp = Stamp::of(&metadata);
                    size = size.checked_add(usize::try_from(metadata.len()).ok()?)?;
                    (size <= remaining && metadata.is_file() && stamp.settled()).then_some(stamp)
                })
                .collect::<Option<Vec<_>>>()?;
            let bytes = artifact_cache::read_relink_objects(&relink.objects)?;
            if !relink
                .objects
                .iter()
                .zip(&stamps)
                .all(|((path, _), &stamp)| current(path, stamp))
            {
                return None;
            }
            remaining -= size;
            Some(ExecutableObjects {
                inputs: relink.objects,
                stamps,
                bytes,
            })
        })();
        let mut archives = BTreeMap::new();
        for path in relink.dependencies {
            if !published.contains(path.as_path()) {
                continue;
            }
            if let Ok(Some((bytes, Some(stamp)))) = read_object_with_limit(&path, remaining as u64)
                && let Some(left) = remaining.checked_sub(bytes.len())
            {
                remaining = left;
                archives.insert(path, (bytes, stamp));
            }
        }
        Some(Self {
            executable,
            archives,
        })
    }

    pub(super) fn take_executable(&mut self, files: &[ObjectFile]) -> Option<Vec<Vec<u8>>> {
        let executable = self.executable.take()?;
        (executable.inputs == files
            && files
                .iter()
                .zip(executable.stamps)
                .all(|((path, _), stamp)| current(path, stamp)))
        .then_some(executable.bytes)
    }

    pub(super) fn take_archive(&mut self, path: &Path) -> Option<ArchiveBytes> {
        let (bytes, stamp) = self.archives.remove(path)?;
        current(path, stamp).then_some((bytes, Some(stamp)))
    }
}

fn current(path: &Path, stamp: Stamp) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && Stamp::of(&metadata) == stamp)
}

struct CheckedSymbols {
    output: PathBuf,
    symbols: [u8; 32],
    paths: Vec<PathBuf>,
    archives: Vec<ArchiveSymbols>,
    #[cfg(target_os = "macos")]
    image: Option<[u8; 32]>,
}

impl CheckedSymbols {
    fn matches(&self, output: &Path, relink: &Relink) -> bool {
        self.output == output && self.symbols == relink.symbols && self.paths == relink.dependencies
    }
}

struct ArchiveSymbols {
    stamp: Option<Stamp>,
    #[cfg(target_os = "macos")]
    object_count: usize,
    symbols: [u8; 32],
    units: Option<Vec<UnitSymbols>>,
}

#[derive(Clone, Copy)]
struct UnitSymbols {
    object: [u8; 32],
    symbols: [u8; 32],
}

pub(super) fn enabled() -> bool {
    crate::session::daemon_serving() && std::env::var_os("FLUX_EXPERIMENT_RELINK_SYMBOLS").is_some()
}

pub(super) fn read(path: &Path) -> io::Result<ArchiveBytes> {
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let stamp = Stamp::of(&metadata);
    let mut bytes = Vec::with_capacity(metadata.len().try_into().unwrap_or(0));
    file.read_to_end(&mut bytes)?;
    let stable = metadata.is_file()
        && stamp.settled()
        && file.metadata().is_ok_and(|now| Stamp::of(&now) == stamp);
    Ok((bytes, stable.then_some(stamp)))
}

pub(super) fn read_object(path: &Path) -> Result<Option<ArchiveBytes>, String> {
    read_object_with_limit(path, u64::MAX)
}

fn read_object_with_limit(path: &Path, limit: u64) -> Result<Option<ArchiveBytes>, String> {
    let read = || {
        let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let before = file.metadata().map_err(|error| error.to_string())?;
        if !before.is_file() || before.len() > limit {
            return Ok(None);
        }
        let object = flib::ArchiveIndex::read_object(&mut file, before.len())
            .map_err(|error| error.to_string())?;
        let stamp = Stamp::of(&before);
        if !std::fs::metadata(path).is_ok_and(|after| Stamp::of(&after) == stamp) {
            return Ok(None);
        }
        Ok::<_, String>(object.map(|bytes| (bytes, stamp.settled().then_some(stamp))))
    };
    read().map_err(|error| format!("cannot read {}: {error}", path.display()))
}

fn object_digests(objects: &[(PathBuf, &[u8])]) -> Vec<[u8; 32]> {
    let hash = |objects: &[(PathBuf, &[u8])]| {
        objects
            .iter()
            .map(|(_, bytes)| *blake3::hash(bytes).as_bytes())
            .collect::<Vec<_>>()
    };
    let bytes: usize = objects.iter().map(|(_, bytes)| bytes.len()).sum();
    let workers = flux_codegen::workers::limit()
        .get()
        .min(4)
        .min(objects.len().div_ceil(4))
        .min(bytes / (2 * 1024 * 1024));
    if workers < 2 {
        return hash(objects);
    }
    std::thread::scope(|scope| {
        let mut chunks = objects.chunks(objects.len().div_ceil(workers));
        let first = chunks.next().unwrap_or_default();
        let helpers: Vec<_> = chunks
            .map(|chunk| scope.spawn(move || hash(chunk)))
            .collect();
        let mut digests = hash(first);
        for helper in helpers {
            digests.extend(helper.join().expect("relink object hash worker panicked"));
        }
        digests
    })
}

fn refresh_archive(
    stamp: Option<Stamp>,
    objects: &[(PathBuf, &[u8])],
    previous: Option<&ArchiveSymbols>,
    track_units: bool,
    reused: &mut usize,
) -> Result<ArchiveSymbols, String> {
    let mut retained_union = None;
    let units = if track_units {
        let cached = previous
            .and_then(|archive| archive.units.as_deref())
            .filter(|units| units.len() == objects.len());
        let mut equal = cached.is_some();
        let mut seen = Vec::with_capacity(objects.len());
        let hashed = flib::time("relink object digests", || object_digests(objects));
        for (ordinal, (object, digest)) in objects.iter().zip(hashed).enumerate() {
            let previous = cached.map(|units| units[ordinal]);
            let symbols = if let Some(previous) = previous
                && previous.object == digest
            {
                *reused += 1;
                previous.symbols
            } else {
                dependency_symbols(std::slice::from_ref(object), None)?
            };
            equal &= previous.is_some_and(|unit| unit.symbols == symbols);
            seen.push(UnitSymbols {
                object: digest,
                symbols,
            });
        }
        if equal {
            retained_union = previous.map(|archive| archive.symbols);
        }
        Some(seen)
    } else {
        None
    };
    let symbols = match retained_union {
        Some(symbols) => symbols,
        None => dependency_symbols(objects, None)?,
    };
    Ok(ArchiveSymbols {
        stamp,
        #[cfg(target_os = "macos")]
        object_count: objects.len(),
        symbols,
        units,
    })
}

pub(super) fn matches(
    output: &Path,
    relink: &Relink,
    linked: &[(PathBuf, &[u8])],
    archives: &[(Range<usize>, Option<Stamp>)],
    timings: bool,
) -> Result<Option<Vec<Option<[u8; 32]>>>, String> {
    let mut cache = LAST.lock().expect("relink symbol cache poisoned");
    let prior = cache.as_ref().filter(|prior| prior.matches(output, relink));
    let track_units = std::env::var_os("FLUX_EXPERIMENT_RELINK_UNIT_SYMBOLS").is_some();
    let mut digests = if track_units {
        vec![None; linked.len()]
    } else {
        Vec::new()
    };
    let mut remaining_units = 4096;
    let mut reused = 0;
    let mut unchanged = prior.is_some();
    let mut current = Vec::with_capacity(archives.len());
    for (index, (range, stamp)) in archives.iter().enumerate() {
        let previous = prior.map(|prior| &prior.archives[index]);
        let checked = if let Some(previous) = previous
            && stamp.is_some()
            && *stamp == previous.stamp
        {
            // A settled archive's stamp also identifies its objects for
            // image reuse, so there is no need to retain their digests.
            ArchiveSymbols {
                stamp: *stamp,
                #[cfg(target_os = "macos")]
                object_count: range.len(),
                symbols: previous.symbols,
                units: None,
            }
        } else {
            let objects = &linked[range.clone()];
            let track =
                track_units && stamp.is_none() && (2..=remaining_units).contains(&objects.len());
            let checked = refresh_archive(*stamp, objects, previous, track, &mut reused)?;
            if let Some(units) = &checked.units {
                remaining_units -= objects.len();
                for (slot, unit) in digests[range.clone()].iter_mut().zip(units) {
                    *slot = Some(unit.object);
                }
            }
            checked
        };
        unchanged &= previous.is_some_and(|previous| checked.symbols == previous.symbols);
        current.push(checked);
    }
    // A change within one archive can leave the whole graph's symbol set
    // intact. Keep the original check as a fallback in that case.
    if !unchanged
        && flib::time("relink graph symbol union", || {
            dependency_symbols(linked, None)
        })? != relink.symbols
    {
        return Ok(None);
    }
    *cache = Some(CheckedSymbols {
        output: output.to_owned(),
        symbols: relink.symbols,
        paths: relink.dependencies.clone(),
        archives: current,
        #[cfg(target_os = "macos")]
        image: None,
    });
    if timings && reused != 0 {
        eprintln!("reused {reused} relink unit symbol checks");
    }
    Ok(Some(digests))
}

#[cfg(target_os = "macos")]
pub(crate) fn has_image_proof(output: &Path) -> bool {
    LAST.lock()
        .expect("relink symbol cache poisoned")
        .as_ref()
        .is_some_and(|prior| prior.output == output && prior.image.is_some())
}

#[cfg(target_os = "macos")]
pub(super) fn remember_image(output: &Path, relink: &Relink, digest: [u8; 32]) {
    if let Some(prior) = LAST
        .lock()
        .expect("relink symbol cache poisoned")
        .as_mut()
        .filter(|prior| prior.matches(output, relink))
    {
        prior.image = Some(digest);
    }
}

#[cfg(target_os = "macos")]
pub(super) fn patch_image(
    output: &Path,
    relink: &Relink,
    digest: [u8; 32],
    (path, payload): (&Path, &[u8]),
    native: &flux_codegen::NativeLink,
    interpreter: &Path,
    timings: bool,
) -> Option<[u8; 32]> {
    use crate::artifact_cache::{ImageObjectRevision, ImagePatch};

    let mut cache = LAST.lock().expect("relink symbol cache poisoned");
    let prior = cache
        .as_mut()
        .filter(|prior| prior.matches(output, relink) && prior.image == Some(digest))?;
    let edited = relink
        .dependencies
        .iter()
        .position(|dependency| dependency == path)?;
    // A successful prior link bound these symbol sets and object counts to
    // the retained image. A settled stamp must still match every skipped archive.
    if !prior
        .archives
        .iter()
        .zip(&prior.paths)
        .enumerate()
        .all(|(index, (archive, path))| {
            index == edited || archive.stamp.is_some_and(|stamp| current(path, stamp))
        })
    {
        return None;
    }
    let objects = flib::unpack_objects(payload).ok()?;
    let old = &prior.archives[edited];
    if objects.len() != old.object_count || !(1..=4096).contains(&objects.len()) {
        return None;
    }
    let objects: Vec<_> = objects
        .into_iter()
        .map(|bytes| (path.to_owned(), bytes))
        .collect();
    let mut reused = 0;
    let updated = refresh_archive(None, &objects, Some(old), true, &mut reused).ok()?;
    if updated.symbols != old.symbols {
        return None;
    }
    let mut prefix: Vec<_> = relink
        .objects
        .iter()
        .map(|(_, digest)| ImageObjectRevision::Digest(*digest))
        .collect();
    if let Some(checksum) = flux_metadata::builtins::object_hash(false) {
        prefix.push(ImageObjectRevision::Builtins(checksum.try_into().ok()?));
    }
    let count = prefix.len()
        + prior
            .archives
            .iter()
            .map(|archive| archive.object_count)
            .sum::<usize>();
    let first = prefix.len()
        + prior.archives[..edited]
            .iter()
            .map(|archive| archive.object_count)
            .sum::<usize>();
    let name = path.to_string_lossy();
    let inputs: Vec<_> = objects
        .iter()
        .map(|(_, bytes)| flux_codegen::ObjectInput { name: &name, bytes })
        .collect();
    let image = flux_codegen::jit::Image::padded(&inputs, native, interpreter).ok()?;
    let revisions: Vec<_> = updated
        .units
        .as_ref()?
        .iter()
        .map(|unit| Some(ImageObjectRevision::Digest(unit.object)))
        .collect();
    let digest = artifact_cache::patch_jit_image(
        ImagePatch {
            output,
            digest,
            prefix: &prefix,
            object_count: count,
            range: first..first + objects.len(),
            image: &image,
            revisions: &revisions,
        },
        timings,
    )?;
    prior.archives[edited] = updated;
    prior.image = None;
    Some(digest)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn prefetched_objects_reject_files_changed_before_relink() {
        let scratch =
            crate::scratch::Scratch::new(std::env::temp_dir().join("flux-prefetch-relink"));
        let object = scratch.path().join("root.o");
        let library = scratch.path().join("dep.flib");
        std::fs::write(&object, [1]).unwrap();
        std::fs::write(&library, [2]).unwrap();
        let inputs = vec![(object.clone(), *blake3::hash(&[1]).as_bytes())];
        let stamp = |path: &Path| Stamp::of(&std::fs::metadata(path).unwrap());
        let saved = || PrefetchedRelink {
            executable: Some(ExecutableObjects {
                inputs: inputs.clone(),
                stamps: vec![stamp(&object)],
                bytes: vec![vec![1]],
            }),
            archives: BTreeMap::from([(library.clone(), (vec![2], stamp(&library)))]),
        };
        let mut unchanged = saved();
        assert_eq!(unchanged.take_executable(&inputs), Some(vec![vec![1]]));
        assert_eq!(unchanged.take_archive(&library).unwrap().0, vec![2]);

        let mut changed = saved();
        std::fs::write(&object, [3, 4]).unwrap();
        std::fs::write(&library, [5, 6]).unwrap();
        assert!(changed.take_executable(&inputs).is_none());
        assert!(changed.take_archive(&library).is_none());
    }
}
