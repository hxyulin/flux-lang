//! Native link requests and the resolved inputs of a reusable executable.
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use flux_hir::{NativeKind, NativeLibrary};
use flux_intern::Symbol;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum Kind {
    Static,
    Dylib,
    Framework,
}

/// A worker-safe link request; interned symbols are reconstructed on its thread.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Request {
    libraries: Vec<(String, Kind)>,
    search_paths: Vec<PathBuf>,
    framework_paths: Vec<PathBuf>,
    fold_identical: bool,
    strip_symbols: bool,
}

impl From<&flux_codegen::NativeLink> for Request {
    fn from(link: &flux_codegen::NativeLink) -> Self {
        Self {
            libraries: link
                .libraries
                .iter()
                .map(|library| {
                    (
                        library.name.to_string(),
                        match library.kind {
                            NativeKind::Static => Kind::Static,
                            NativeKind::Dylib => Kind::Dylib,
                            NativeKind::Framework => Kind::Framework,
                        },
                    )
                })
                .collect(),
            search_paths: link.search_paths.clone(),
            framework_paths: link.framework_paths.clone(),
            fold_identical: link.fold_identical,
            strip_symbols: link.strip_symbols,
        }
    }
}

impl Request {
    pub fn link(&self) -> flux_codegen::NativeLink {
        flux_codegen::NativeLink {
            libraries: self
                .libraries
                .iter()
                .map(|(name, kind)| NativeLibrary {
                    name: Symbol::intern(name),
                    kind: match kind {
                        Kind::Static => NativeKind::Static,
                        Kind::Dylib => NativeKind::Dylib,
                        Kind::Framework => NativeKind::Framework,
                    },
                })
                .collect(),
            search_paths: self.search_paths.clone(),
            framework_paths: self.framework_paths.clone(),
            fold_identical: self.fold_identical,
            strip_symbols: self.strip_symbols,
        }
    }

    pub(crate) fn configuration(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Input {
    path: PathBuf,
    resolved: PathBuf,
    hash: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Snapshot {
    request: Request,
    inputs: Vec<Input>,
    context: [u8; 32],
}

/// Only the SDK selection can be reused. Resolve libraries and hash the
/// selected files on every observation, including the one after linking.
pub(crate) fn daemon_sdk() -> Option<PathBuf> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && crate::session::daemon_serving()
        && std::env::var_os("FLUX_EXPERIMENT_CACHED_HOST_SDK").is_some()
    {
        crate::host_cache::discover_sdk_for_probe()
    } else {
        None
    }
}

impl Snapshot {
    pub(crate) fn capture(link: &flux_codegen::NativeLink) -> Result<Self, String> {
        Self::capture_in_sdk(link, daemon_sdk().as_deref())
    }

    pub(crate) fn capture_in_sdk(
        link: &flux_codegen::NativeLink,
        sdk: Option<&Path>,
    ) -> Result<Self, String> {
        let target = flux_codegen::Target::host().ok_or("unsupported native link target")?;
        let resolved = match sdk {
            Some(path) => flux_codegen::macos_link_inputs(link, path),
            None => flux_codegen::native_link_inputs(target, link),
        }
        .map_err(|error| error.to_string())?;
        Self::from_resolved(link, resolved)
    }

    pub(crate) fn from_resolved(
        link: &flux_codegen::NativeLink,
        resolved: flux_codegen::NativeLinkInputs,
    ) -> Result<Self, String> {
        let inputs = resolved
            .files
            .into_iter()
            .map(|path| {
                let resolved = path.canonicalize().map_err(|error| error.to_string())?;
                if path.to_str().is_none() || resolved.to_str().is_none() {
                    return Err("native link input path is not utf-8".into());
                }
                let hash = crate::artifact_cache::hash_file(&path)?;
                Ok(Input {
                    path,
                    resolved,
                    hash,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            request: Request::from(link),
            inputs,
            context: blake3::hash(&resolved.context).into(),
        })
    }

    pub(crate) fn matches_request(&self, link: &flux_codegen::NativeLink) -> bool {
        self.request == Request::from(link)
    }

    pub(crate) fn matches_consumed(&self, inputs: &flux_codegen::NativeLinkInputs) -> bool {
        self.context == <[u8; 32]>::from(blake3::hash(&inputs.context))
            && self
                .inputs
                .iter()
                .map(|input| &input.path)
                .eq(inputs.files.iter())
    }

    pub(crate) fn is_fresh(&self) -> bool {
        Self::capture(&self.request.link()).is_ok_and(|current| current == *self)
    }

    /// Whether the inputs of a link with this SDK are still the same files.
    /// The snapshot names the SDK, so a build that selects another one later
    /// does not find it fresh.
    pub(crate) fn is_fresh_in(&self, sdk: &Path) -> bool {
        Self::capture_in_sdk(&self.request.link(), Some(sdk)).is_ok_and(|current| current == *self)
    }
}

/// The loaded native inputs of one link, and their snapshot.
pub(crate) struct Prepared {
    pub(crate) resolved: flux_codegen::ResolvedMacosLink,
    pub(crate) snapshot: Snapshot,
}

impl Prepared {
    pub(crate) fn load(link: &flux_codegen::NativeLink, sdk: Option<PathBuf>) -> Option<Self> {
        let resolved = match sdk {
            Some(sdk) => flux_codegen::ResolvedMacosLink::resolve_in_sdk(link, sdk),
            None => flux_codegen::ResolvedMacosLink::resolve(link),
        }
        .ok()?;
        let snapshot = Snapshot::from_resolved(link, resolved.inputs()).ok()?;
        Some(Self { resolved, snapshot })
    }
}

/// Loads native link inputs while the executable still compiles. Selecting
/// the SDK starts `xcrun`, which takes longer than reading the inputs.
pub(crate) struct Ahead(Mutex<Progress>);

enum Progress {
    Running(std::thread::JoinHandle<Option<Prepared>>),
    Selected(PathBuf),
    Failed,
}

impl Ahead {
    /// Starts loading what `link` requests, or returns `None` where the link
    /// does not use a macOS SDK or the job may use only one thread.
    pub(crate) fn start(link: &flux_codegen::NativeLink) -> Option<Self> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || crate::backend_workers::limit().get() < 2
        {
            return None;
        }
        let link = link.clone();
        let worker = std::thread::Builder::new()
            .spawn(move || Prepared::load(&link, None))
            .ok()?;
        Some(Self(Mutex::new(Progress::Running(worker))))
    }

    /// The inputs of `link`. A dependency can add libraries to the request
    /// after the load started. Such a link, and each later one, loads its
    /// inputs here with the SDK that the first load selected.
    pub(crate) fn inputs(&self, link: &flux_codegen::NativeLink) -> Option<Prepared> {
        let mut progress = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let sdk = match std::mem::replace(&mut *progress, Progress::Failed) {
            Progress::Running(worker) => {
                let loaded = worker.join().ok().flatten()?;
                let sdk = loaded.resolved.sdk().to_owned();
                if loaded.snapshot.matches_request(link) {
                    *progress = Progress::Selected(sdk);
                    return Some(loaded);
                }
                sdk
            }
            Progress::Selected(sdk) => sdk,
            Progress::Failed => return None,
        };
        *progress = Progress::Selected(sdk.clone());
        Prepared::load(link, Some(sdk))
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn inputs_loaded_ahead_match_a_direct_load() {
        let request = flux_codegen::NativeLink::default();
        assert!(
            Ahead::start(&request).is_none(),
            "one thread loads nothing ahead"
        );
        crate::backend_workers::with_limit(2, || {
            let ahead = Ahead::start(&request).unwrap();
            let loaded = ahead.inputs(&request).unwrap();
            assert_eq!(loaded.snapshot, Snapshot::capture(&request).unwrap());
            assert!(loaded.snapshot.is_fresh_in(loaded.resolved.sdk()));
            // A dependency added a library after the load started.
            let mut extended = request.clone();
            extended.add_library(NativeLibrary {
                name: Symbol::intern("z"),
                kind: NativeKind::Dylib,
            });
            for _ in 0..2 {
                let loaded = ahead.inputs(&extended).unwrap();
                assert_eq!(loaded.snapshot, Snapshot::capture(&extended).unwrap());
            }
            let early = Ahead::start(&request).unwrap();
            let loaded = early.inputs(&extended).unwrap();
            assert_eq!(loaded.snapshot, Snapshot::capture(&extended).unwrap());
        });
    }

    #[test]
    fn a_snapshot_is_not_fresh_after_its_library_changes() {
        let directory =
            std::env::temp_dir().join(format!("flux-native-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let archive = directory.join("libahead.a");
        std::fs::write(&archive, b"!<arch>\n").unwrap();
        let mut request = flux_codegen::NativeLink::default();
        request.add_search_path(directory.clone());
        request.add_library(NativeLibrary {
            name: Symbol::intern("ahead"),
            kind: NativeKind::Static,
        });
        crate::backend_workers::with_limit(2, || {
            let ahead = Ahead::start(&request).unwrap();
            let loaded = ahead.inputs(&request).unwrap();
            let sdk = loaded.resolved.sdk().to_owned();
            assert!(loaded.snapshot.is_fresh_in(&sdk));
            std::fs::write(&archive, b"!<arch>\n\n").unwrap();
            assert!(!loaded.snapshot.is_fresh_in(&sdk));
        });
        std::fs::remove_dir_all(directory).unwrap();
    }
}
