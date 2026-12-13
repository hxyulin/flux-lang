//! Native debug linking with a retained library for unchanged objects.
mod macho;
mod prepare;

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flux_codegen::{NativeLink, ObjectInput};
use serde::{Deserialize, Serialize};

use crate::native_link::{Request, Snapshot};
use flux_metadata::flib::executable::Stamp;

use super::{ImageObjectRevision, Relink};

#[derive(Clone, Deserialize, Serialize)]
pub struct Published {
    request: Request,
    path: PathBuf,
    stamp: Stamp,
    digest: [u8; 32],
    dependencies: prepare::Dependencies,
    #[serde(default)]
    root_unit: bool,
}

impl Published {
    pub(super) fn current(&self) -> bool {
        self.inputs_current() && super::hash_split_library(&self.path).ok() == Some(self.digest)
    }

    fn inputs_current(&self) -> bool {
        (if self.root_unit {
            super::native_root_enabled()
        } else {
            enabled()
        }) && std::fs::symlink_metadata(&self.path)
            .is_ok_and(|entry| entry.is_file() && Stamp::of(&entry) == self.stamp)
            && self.dependencies.current()
    }

    pub fn current_at(&self, output: &Path) -> bool {
        output
            .parent()
            .and_then(|path| path.canonicalize().ok())
            .as_deref()
            == self.path.parent()
            && self.current()
    }

    fn same_library(&self, other: &Self) -> bool {
        self.path == other.path && self.stamp == other.stamp && self.digest == other.digest
    }

    pub(super) fn matches(&self, request: &NativeLink) -> bool {
        self.request == request.into()
    }
}

pub(crate) fn enabled() -> bool {
    std::env::var_os("FLUX_EXPERIMENT_NATIVE_DEBUG_SPLIT").is_some()
}

type Root = (usize, Option<(String, [u8; 32])>);

struct Prepared {
    providers: Option<Vec<usize>>,
    hot: usize,
    interface: macho::Interface,
    exports: BTreeSet<String>,
    published: Published,
    linker: flux_codegen::jit::NativeSplitLinker,
}

#[derive(Clone, Copy)]
struct Observed {
    digest: [u8; 32],
    revision: Option<ImageObjectRevision>,
}

struct Last {
    output: PathBuf,
    native: Request,
    root_count: Option<usize>,
    public_exports: Option<(BTreeSet<String>, Snapshot)>,
    objects: Vec<Observed>,
    prepared: Option<Prepared>,
    alternate: Option<Prepared>,
    projection: Option<Projection>,
}

struct Projection {
    relink: Relink,
    archives: Vec<(Range<usize>, Option<Stamp>)>,
    prefix: usize,
    builtins: Option<[u8; 32]>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

pub(super) fn clear_cache() {
    *LAST.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

pub(crate) fn write(
    inputs: &[ObjectInput<'_>],
    output: &Path,
    native: &NativeLink,
    revisions: Option<&[Option<ImageObjectRevision>]>,
    timings: bool,
) -> Option<Published> {
    if !enabled() || !crate::session::daemon_serving() {
        return None;
    }
    // Full compilations have no retained object revisions. Let the normal
    // image path handle those builds without hashing their inputs here.
    write_split(inputs, output, native, revisions?, None, None, timings)
}

pub(crate) fn write_root(
    inputs: &[ObjectInput<'_>],
    output: &Path,
    native: &NativeLink,
    (root_count, bridge): Root,
    edited_dependency: Option<Range<usize>>,
    revisions: &[Option<ImageObjectRevision>],
    timings: bool,
) -> Option<Published> {
    if !super::native_root_enabled()
        || !crate::session::daemon_serving()
        || !(1..=inputs.len()).contains(&root_count)
        || inputs.len() != revisions.len()
        || (root_count == 1 && !super::early_root_split())
    {
        return None;
    }
    write_split(
        inputs,
        output,
        native,
        revisions,
        Some((root_count, bridge)),
        edited_dependency,
        timings,
    )
}

fn write_split(
    inputs: &[ObjectInput<'_>],
    output: &Path,
    native: &NativeLink,
    revisions: &[Option<ImageObjectRevision>],
    root: Option<Root>,
    edited_dependency: Option<Range<usize>>,
    timings: bool,
) -> Option<Published> {
    let root_count = root.as_ref().map(|r| r.0);
    let root_unit = root_count.is_some();
    let parent = output.parent()?.canonicalize().ok()?;
    let target = parent.join(output.file_name()?);
    let mut last = LAST.try_lock().ok()?;
    let native_request = Request::from(native);
    let prior = last.take().filter(|previous| {
        previous.output == target
            && previous.native == native_request
            && (previous.root_count == root_count && previous.objects.len() == inputs.len()
                || previous
                    .root_count
                    .zip(root_count)
                    .is_some_and(|(old, new)| {
                        old < new
                            && super::early_root_split()
                            && previous.prepared.is_none()
                            && previous.objects.len() - old == inputs.len() - new
                    }))
    });
    let objects = observe(inputs, revisions, prior.as_ref(), root_count);
    let mut current = Last {
        output: target.clone(),
        native: native_request,
        root_count,
        public_exports: None,
        objects,
        prepared: None,
        alternate: None,
        projection: None,
    };
    let published = prior.and_then(|previous| {
        if root_count == Some(1) {
            return None;
        }
        let mut changed = previous
            .objects
            .iter()
            .zip(&current.objects)
            .enumerate()
            .filter(|(_, (old, new))| old.digest != new.digest);
        let first = changed.next().map(|(index, _)| index);
        let next = changed.next().map(|(index, _)| index);
        let multiple_roots_changed = next
            .zip(root_count)
            .is_some_and(|(index, count)| index < count);
        let repartitioned = previous.root_count != root_count
            || (multiple_roots_changed && previous.prepared.is_none() && super::early_root_split());
        let (hot, second) = if repartitioned {
            // The initial full link may have had only one executable object.
            // Use its public exports to prepare a fresh library from the current
            // objects. No code from the old layout can be reused here.
            let roots = root_count?;
            if !inputs[..roots]
                .iter()
                .all(|input| macho::private_root(input.bytes))
                || previous.objects[previous.root_count?..]
                    .iter()
                    .zip(&current.objects[roots..])
                    .any(|(a, b)| a.digest != b.digest)
            {
                return None;
            }
            (roots - 1, None)
        } else {
            (
                first.or_else(|| previous.prepared.as_ref().map(|prepared| prepared.hot))?,
                next,
            )
        };
        if root_count.is_some_and(|count| hot >= count) {
            return None;
        }
        let mut interface = macho::interface(inputs[hot].bytes, root_unit)?;
        interface.bridge = root.and_then(|(_, bridge)| bridge);
        if repartitioned && interface.bridge.is_none() && interface.exports().count() != 1 {
            return None;
        }
        if let Some(index) = second {
            // The entry probe appends its freshly compiled unit last. Every
            // other object outside the pair must have its original digest.
            if changed.next().is_some()
                || !edited_dependency?.contains(&index)
                || hot + 1 != root_count?
            {
                return None;
            }
            interface.include_dependency(index, inputs[index].bytes)?;
        }
        let mut changed_calls = None;
        let prepared = previous.prepared.and_then(|mut prepared| {
            if prepared.hot != hot {
                return None;
            }
            // The caller may alternate between two sets of imports. Keep
            // one prior library only while every other object, the checked
            // bridge ABI and the specialization graph remain unchanged.
            let same_bridge = second.is_none()
                && Some(hot + 1) == root_count
                && interface.bridge.is_some()
                && prepared.interface.bridge == interface.bridge
                && prepared.interface.dependency_index().is_none();
            if same_bridge {
                current.alternate = previous.alternate;
                if let Some(other) = &mut current.alternate
                    && other.interface == interface
                {
                    std::mem::swap(&mut prepared, other);
                }
            }
            if !prepared.published.current() {
                return None;
            }
            if prepared.interface != interface {
                if !same_bridge {
                    return None;
                }
                let providers = interface.direct_imports(inputs[hot].bytes)
                    .then(|| interface.providers(&prepared, inputs, revisions))
                    .flatten();
                let Some(providers) = providers else {
                    current.alternate = Some(prepared);
                    return None;
                };
                changed_calls = Some(providers.len());
                prepared.providers = Some(providers);
                prepared.interface = interface.clone();
            } else if prepared.providers.is_some() && !interface.direct_imports(inputs[hot].bytes) {
                return None;
            }
            Some(prepared)
        });
        let reused = prepared.is_some();
        let prepared = match prepared {
            Some(prepared) => prepared,
            None => {
                let start = std::time::Instant::now();
                let public_exports = if root_unit {
                    let (exports, snapshot) = previous.public_exports.as_ref()?;
                    if !snapshot.is_fresh() {
                        return None;
                    }
                    Some(exports)
                } else {
                    None
                };
                let prepared = prepare::library(
                    inputs,
                    native,
                    &target,
                    hot,
                    interface,
                    public_exports,
                    timings,
                )?;
                if timings {
                    eprintln!("prepared native debug library in {:.2?}", start.elapsed());
                }
                prepared
            }
        };
        let bytes = macho::expose(inputs[hot].bytes, &prepared.exports)?;
        let parent_current = || {
            output
                .parent()
                .and_then(|path| path.canonicalize().ok())
                .as_ref()
                == Some(&parent)
        };
        let written = if root_unit {
            prepare::write_root(
                &prepared,
                &bytes,
                second
                    .into_iter()
                    .chain(prepared.providers.iter().flatten().copied())
                    .map(|index| inputs[index].bytes),
                &target,
                parent_current,
                timings,
            )
        } else {
            prepared.linker.write(&bytes, &target).is_ok() && parent_current()
        };
        let published = written.then(|| prepared.published.clone());
        if root_unit && !written {
            if !reused {
                // A failed staged link never published an executable using this library.
                let _ = std::fs::remove_file(&prepared.published.path);
            }
        } else {
            current.public_exports = previous.public_exports;
            current.prepared = Some(prepared);
        }
        if timings && written && second.is_some() {
            if reused {
                eprintln!("reused native library for entry and dependency");
            } else {
                eprintln!("linked native entry and dependency together");
            }
        } else if timings && written && root_unit {
            if let Some(count) = changed_calls {
                eprintln!("reused native library across a private call change with {count} specialization units");
            }
            if repartitioned {
                eprintln!("prepared native library during root partitioning");
            }
            eprintln!("linked native root unit {}", output.display());
        } else if timings && written {
            eprintln!("linked native debug executable {}", output.display());
        }
        published
    });
    *last = Some(current);
    published
}

/// A successful full link identifies the public symbols a split link must keep.
pub(crate) fn remember_root_exports(
    output: &Path,
    native: &NativeLink,
    root_count: usize,
    snapshot: &Snapshot,
) {
    let Some(target) = canonical_output(output) else {
        return;
    };
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    if let Some(last) = last.as_mut().filter(|last| {
        last.output == target && last.root_count == Some(root_count) && last.native == native.into()
    }) {
        last.public_exports = std::fs::read(&target)
            .ok()
            .and_then(|bytes| macho::executable_exports(&bytes))
            .map(|exports| (exports, snapshot.clone()));
    }
}

/// Binds the prepared library to the ordinary relink's verified object layout.
pub(crate) fn remember_relink(
    output: &Path,
    relink: &Relink,
    archives: &[(Range<usize>, Option<Stamp>)],
    published: &Published,
) {
    let Some(target) = canonical_output(output) else {
        return;
    };
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    let Some(last) = last.as_mut().filter(|last| {
        last.output == target
            && last.root_count.is_none()
            && last
                .prepared
                .as_ref()
                .is_some_and(|prepared| prepared.published.same_library(published))
    }) else {
        return;
    };
    let Some((range, _)) = archives.last() else {
        return;
    };
    let Some(prefix) = last.objects.len().checked_sub(range.end) else {
        return;
    };
    let builtins =
        flux_metadata::builtins::object_hash(false).and_then(|hash| hash.try_into().ok());
    if archives.len() != relink.dependencies.len()
        || prefix != relink.objects.len() + usize::from(builtins.is_some())
    {
        return;
    }
    last.projection = Some(Projection {
        relink: relink.clone(),
        archives: archives.to_vec(),
        prefix,
        builtins,
    });
}

fn canonical_output(output: &Path) -> Option<PathBuf> {
    Some(
        output
            .parent()?
            .canonicalize()
            .ok()?
            .join(output.file_name()?),
    )
}

/// Relinks a projected producer when the previously linked graph proves
/// every stable object is already in the prepared native library.
pub(crate) fn project(
    output: &Path,
    staged: &Path,
    relink: &Relink,
    previous: &Published,
    native: &NativeLink,
    producer: &Path,
    replacement: &[Vec<u8>],
) -> Option<Published> {
    let target = canonical_output(output)?;
    let last = LAST.try_lock().ok()?;
    let last = last.as_ref().filter(|last| {
        last.output == target && last.root_count.is_none() && last.native == native.into()
    })?;
    let prepared = last.prepared.as_ref()?;
    let projection = last.projection.as_ref()?;
    if &projection.relink != relink
        || !prepared.published.same_library(previous)
        || !prepared.published.current_at(output)
        || projection.builtins
            != flux_metadata::builtins::object_hash(false).and_then(|hash| hash.try_into().ok())
    {
        return None;
    }
    let edited = relink
        .dependencies
        .iter()
        .position(|path| path == producer)?;
    if !projection
        .archives
        .iter()
        .zip(&relink.dependencies)
        .enumerate()
        .all(|(index, ((_, stamp), path))| {
            index == edited
                || stamp.is_some_and(|stamp| {
                    std::fs::metadata(path)
                        .is_ok_and(|entry| entry.is_file() && Stamp::of(&entry) == stamp)
                })
        })
    {
        return None;
    }
    let range = &projection.archives[edited].0;
    let range = range.start + projection.prefix..range.end + projection.prefix;
    if !range.contains(&prepared.hot) || range.len() != replacement.len() {
        return None;
    }
    for (index, bytes) in range.clone().zip(replacement) {
        if index != prepared.hot && blake3::hash(bytes).as_bytes() != &last.objects[index].digest {
            return None;
        }
    }
    let hot = &replacement[prepared.hot - range.start];
    let interface = macho::interface(hot, false)?;
    if interface != prepared.interface {
        return None;
    }
    let hot = macho::expose(hot, &prepared.exports)?;
    prepared.linker.write(&hot, staged).ok()?;
    Some(prepared.published.clone())
}

fn observe(
    inputs: &[ObjectInput<'_>],
    revisions: &[Option<ImageObjectRevision>],
    prior: Option<&Last>,
    root_count: Option<usize>,
) -> Vec<Observed> {
    // Object revisions refer to the suffix after the executable units.
    // Its offset can change when the first edit splits the executable.
    let retained = prior.and_then(|state| state.objects.get(state.root_count.unwrap_or(0)..));
    let roots = root_count.unwrap_or(0);
    inputs
        .iter()
        .enumerate()
        .map(|(index, input)| {
            let revision = revisions.get(index).copied().flatten();
            if revision.is_some()
                && let Some(previous) = index.checked_sub(roots).and_then(|i| retained?.get(i))
                && previous.revision == revision
            {
                return *previous;
            }
            let digest = match revision {
                Some(ImageObjectRevision::Digest(digest)) => digest,
                _ => *blake3::hash(input.bytes).as_bytes(),
            };
            Observed { digest, revision }
        })
        .collect()
}
