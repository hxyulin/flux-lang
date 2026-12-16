//! Native link requests and the resolved inputs of a reusable executable.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use flux_codegen::{NativeLink, ResolvedMacosLink};
use flux_hir::{NativeKind, NativeLibrary};
use flux_intern::Symbol;
use flux_metadata::flib::observation;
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

/// The loaded native inputs of one link, and their snapshot.
pub(crate) struct Prepared {
    pub(crate) resolved: ResolvedMacosLink,
    pub(crate) snapshot: Snapshot,
}

impl Prepared {
    fn of(link: &NativeLink, resolved: ResolvedMacosLink) -> Option<Self> {
        let snapshot = Snapshot::from_resolved(link, resolved.inputs()).ok()?;
        Some(Self { resolved, snapshot })
    }
}

/// The inputs of one file selection, as the running request observed them.
#[derive(Default)]
struct Observation {
    snapshot: OnceLock<Option<Snapshot>>,
    /// The files a link can still take instead of loading them again.
    loaded: Mutex<Option<ResolvedMacosLink>>,
}

/// What the running request knows about its native files.
#[derive(Default)]
struct Observations {
    links: Vec<(NativeLink, Arc<Observation>)>,
    sdk: Arc<OnceLock<Option<PathBuf>>>,
    sdk_record: Option<PathBuf>,
}

/// `None` outside of a request.
static OBSERVED: Mutex<Option<Observations>> = Mutex::new(None);

fn observed() -> MutexGuard<'static, Option<Observations>> {
    OBSERVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The files that one package request has read.
///
/// Checks that decide about reuse share one observation of each selection of
/// files. A link verifies the files it used once more before it is recorded.
pub struct RequestScope {
    _sdk: flux_codegen::SdkScope,
    _files: observation::RequestScope,
}

impl RequestScope {
    #[must_use]
    pub fn enter() -> Self {
        *observed() = Some(Observations::default());
        Self {
            _sdk: flux_codegen::SdkScope::enter(),
            _files: observation::RequestScope::enter(),
        }
    }

    /// Names the file that keeps a confirmed SDK selection between requests.
    /// Takes effect before the first link is observed.
    pub fn keep_sdk(&self, record: PathBuf) {
        if let Some(observed) = &mut *observed() {
            observed.sdk_record = Some(record);
        }
    }

    /// Starts observing the files of `links` beside the rest of the request.
    pub fn prefetch(&self, links: impl IntoIterator<Item = NativeLink>) {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return;
        }
        links.into_iter().for_each(prefetch);
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        *observed() = None;
    }
}

/// Observes the files of `link` on another thread, if a request is running.
pub(crate) fn prefetch(link: NativeLink) {
    if let Some(observation) = Observation::of(&link) {
        // Without a thread the first check that needs the files loads them.
        let _ = std::thread::Builder::new()
            .name("native link inputs".into())
            .spawn(move || {
                observation.snapshot(&link);
            });
    }
}

/// Forgets the observed files before running code that can change them.
pub(crate) fn forget_observations() {
    if let Some(observed) = &mut *observed() {
        observed.links.clear();
    }
    observation::forget();
}

impl Observation {
    fn of(link: &NativeLink) -> Option<Arc<Self>> {
        let selection = link.file_selection();
        let mut observed = observed();
        let observed = &mut observed.as_mut()?.links;
        if let Some((_, known)) = observed.iter().find(|(known, _)| *known == selection) {
            return Some(Arc::clone(known));
        }
        let observation = Arc::new(Self::default());
        observed.push((selection, Arc::clone(&observation)));
        Some(observation)
    }

    fn snapshot(&self, link: &NativeLink) -> Option<&Snapshot> {
        self.snapshot
            .get_or_init(|| {
                if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    return Snapshot::capture(link).ok();
                }
                let resolved = resolve(link)?;
                let snapshot = Snapshot::from_resolved(link, resolved.inputs()).ok()?;
                *self.loaded.lock().unwrap_or_else(PoisonError::into_inner) = Some(resolved);
                Some(snapshot)
            })
            .as_ref()
    }
}

/// The inputs `link` resolves to in the running request.
pub(crate) fn observe(link: &NativeLink) -> Result<Snapshot, String> {
    match Observation::of(link)
        .as_deref()
        .and_then(|o| o.snapshot(link))
    {
        Some(snapshot) => Ok(Snapshot {
            request: Request::from(link),
            ..snapshot.clone()
        }),
        None => Snapshot::capture(link),
    }
}

/// The loaded files of a macOS link, with a description of them from before
/// the link. The caller compares it with the files again afterwards.
pub(crate) fn load(link: &NativeLink) -> Option<Prepared> {
    if let Some(observation) = Observation::of(link) {
        let snapshot = observation.snapshot(link)?;
        let loaded = observation
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(loaded) = loaded {
            let snapshot = Snapshot {
                request: Request::from(link),
                ..snapshot.clone()
            };
            return Some(Prepared {
                resolved: loaded.for_link(link),
                snapshot,
            });
        }
    }
    Prepared::of(link, resolve(link)?)
}

fn resolve(link: &NativeLink) -> Option<ResolvedMacosLink> {
    match request_sdk() {
        Some(sdk) => ResolvedMacosLink::resolve_in_sdk(link, sdk),
        None => ResolvedMacosLink::resolve(link),
    }
    .ok()
}

/// The SDK of the running request. The libraries of a link are still resolved
/// and hashed on every observation, including the one after linking.
pub(crate) fn request_sdk() -> Option<PathBuf> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let request = observed()
            .as_ref()
            .map(|observed| (observed.sdk.clone(), observed.sdk_record.clone()));
        match request {
            Some((sdk, record)) => sdk
                .get_or_init(|| {
                    let sdk = crate::host_cache::confirmed_sdk(record.as_deref())?;
                    flux_codegen::select_macos_sdk(&sdk);
                    Some(sdk)
                })
                .clone(),
            None if crate::session::daemon_serving() => crate::host_cache::confirmed_sdk(None),
            None => None,
        }
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    None
}

impl Snapshot {
    pub(crate) fn capture(link: &flux_codegen::NativeLink) -> Result<Self, String> {
        Self::capture_in_sdk(link, request_sdk().as_deref())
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

    pub(crate) fn link(&self) -> NativeLink {
        self.request.link()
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

    /// Resolves and reads the files again, as a finished link has to.
    pub(crate) fn is_fresh(&self) -> bool {
        Self::capture(&self.request.link()).is_ok_and(|current| current == *self)
    }

    /// Whether the inputs of a link with this SDK are still the same files.
    /// The snapshot names the SDK, so a build that selects another one later
    /// does not find it fresh.
    pub(crate) fn is_fresh_in(&self, sdk: &Path) -> bool {
        Self::capture_in_sdk(&self.request.link(), Some(sdk)).is_ok_and(|current| current == *self)
    }

    /// Compares with the files as the running request observed them.
    pub(crate) fn matches_request_files(&self) -> bool {
        observe(&self.request.link()).is_ok_and(|current| current == *self)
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
    pub(crate) fn start(link: &NativeLink) -> Option<Self> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || crate::backend_workers::limit().get() < 2
        {
            return None;
        }
        let link = link.clone();
        let worker = std::thread::Builder::new()
            .spawn(move || load(&link))
            .ok()?;
        Some(Self(Mutex::new(Progress::Running(worker))))
    }

    /// The inputs of `link`. A dependency can add libraries to the request
    /// after the load started. Such a link, and each later one, loads its
    /// inputs here with the SDK that the first load selected.
    pub(crate) fn inputs(&self, link: &NativeLink) -> Option<Prepared> {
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
        Prepared::of(link, ResolvedMacosLink::resolve_in_sdk(link, sdk).ok()?)
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    /// The scope belongs to the process, so one test covers all of it.
    #[test]
    fn observations_last_until_they_are_forgotten_or_the_request_ends() {
        let scratch = Scratch::new(std::env::temp_dir().join("flux-observed-link"));
        let archive = scratch.path().join("libprobe.a");
        let write = |tail: &[u8]| std::fs::write(&archive, [b"!<arch>\n", tail].concat()).unwrap();
        let link = NativeLink {
            libraries: vec![NativeLibrary {
                name: Symbol::intern("probe"),
                kind: NativeKind::Static,
            }],
            search_paths: vec![scratch.path().to_owned()],
            ..NativeLink::default()
        };
        let stripped = NativeLink {
            strip_symbols: true,
            ..link.clone()
        };
        write(b"A");
        let recorded = Snapshot::capture(&link).unwrap();
        {
            let scope = RequestScope::enter();
            scope.prefetch([link.clone()]);
            assert!(recorded.matches_request_files());
            // Options that select no files share the observation, and the
            // answer still belongs to the link that asked.
            let other = observe(&stripped).unwrap();
            assert_eq!(other.inputs, recorded.inputs);
            assert!(other.matches_request(&stripped) && other != recorded);

            write(b"B");
            assert!(
                recorded.matches_request_files(),
                "observed files are read once"
            );
            // A finished link reads the files again.
            assert!(!recorded.is_fresh());
            forget_observations();
            assert!(!recorded.matches_request_files());
        }
        write(b"A");
        assert!(recorded.matches_request_files());
        write(b"B");
        assert!(!recorded.matches_request_files(), "outside of a request");
    }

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
