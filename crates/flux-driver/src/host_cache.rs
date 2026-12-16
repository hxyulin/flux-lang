//! Reuse of compiled host executables, without reusing their execution effects.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use flux_hir::flib::{Encode, Encoder};
use serde::{Deserialize, Serialize};

use crate::build::CompileRequest;
use crate::flib::executable::Stamp;
use crate::flib::freshness::{CheckedSources, Snapshot};
use crate::hex_bytes::HexBytes;
use crate::proc_macro::local::Export;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod sdk;

#[derive(Deserialize, Serialize)]
struct Record {
    version: u32,
    key: Vec<u8>,
    output: [u8; 32],
    snapshots: Vec<HexBytes>,
}

pub struct HostCache {
    key: Vec<u8>,
    native: Arc<crate::native_link::Snapshot>,
}

struct FreshHost {
    key: Vec<u8>,
    record: Stamp,
    output: Stamp,
    snapshots: Vec<Snapshot>,
    sources: CheckedSources,
}

static FRESH_HOSTS: Mutex<BTreeMap<PathBuf, Arc<FreshHost>>> = Mutex::new(BTreeMap::new());
const MAX_HOSTS: usize = 64;
const MAX_HOST_RECORD: usize = 256 * 1024;

pub(super) fn clear() {
    crate::session::reset(&FRESH_HOSTS);
    sdk::clear();
}

pub fn discover_sdk() -> Option<PathBuf> {
    crate::flib::time("host SDK discovery", || flux_codegen::macos_sdk().ok())
}

/// The SDK of the running request.
pub fn discover_sdk_for_probe() -> Option<PathBuf> {
    crate::native_link::request_sdk().or_else(discover_sdk)
}

/// The macOS SDK, through `record` if its selection is still the one that
/// `xcrun` confirmed.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn confirmed_sdk(record: Option<&Path>) -> Option<PathBuf> {
    sdk::discover(record)
}

/// Link inputs shared by serial host jobs in one package preparation.
pub struct LinkInputs {
    /// An SDK that the caller resolved. The request resolves it otherwise.
    sdk: Option<PathBuf>,
    default: Option<Mutex<Option<Arc<crate::native_link::Snapshot>>>>,
    expected: Option<OnceLock<Arc<crate::native_link::Snapshot>>>,
    stale: std::sync::atomic::AtomicBool,
}

impl LinkInputs {
    pub fn new(serial: bool) -> Self {
        Self {
            sdk: None,
            expected: None,
            default: (serial && cfg!(all(target_os = "macos", target_arch = "aarch64")))
                .then(Mutex::default),
            stale: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn set_sdk(&mut self, sdk: PathBuf) {
        self.sdk = Some(sdk);
    }

    /// Validate the shared default link in parallel with a read-only batch.
    /// A prepared host may check its files immediately. Its result cannot
    /// escape the batch until the current SDK and library inputs agree.
    pub fn probe_batch<T>(
        mut self,
        workers: usize,
        probe: impl FnOnce(&Self, usize) -> Option<T>,
    ) -> Option<T> {
        if workers < 2 || self.default.is_none() || self.sdk.is_none() {
            return probe(&self, workers);
        }
        self.expected = Some(OnceLock::new());
        std::thread::scope(|scope| {
            let current = scope.spawn(|| self.capture(&flux_codegen::NativeLink::default()));
            let result = probe(&self, workers - 1);
            let current = current.join().expect("host link probe panicked");
            if let Some(expected) = self.expected.as_ref().and_then(OnceLock::get)
                && current.ok()?.as_ref() != expected.as_ref()
            {
                return None;
            }
            result
        })
    }

    fn matches(
        &self,
        link: &flux_codegen::NativeLink,
        previous: &Arc<crate::native_link::Snapshot>,
    ) -> bool {
        if let Some(expected) = &self.expected
            && *link == flux_codegen::NativeLink::default()
            && previous.matches_request(link)
        {
            // Only matching snapshots can share the pending verification.
            return expected.get_or_init(|| previous.clone()) == previous;
        }
        self.capture(link).is_ok_and(|current| &current == previous)
    }

    /// Forget the observation before running code that can change SDK files.
    pub fn clear(&self) {
        crate::native_link::forget_observations();
        self.stale.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(default) = &self.default {
            *default.lock().expect("host link inputs poisoned") = None;
        }
    }

    /// Whether a host job compiled or ran since these inputs were created.
    /// Jobs clear the observation before they do either.
    pub fn cleared(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn capture(
        &self,
        link: &flux_codegen::NativeLink,
    ) -> Result<Arc<crate::native_link::Snapshot>, String> {
        let observe = || {
            match &self.sdk {
                Some(sdk) => crate::native_link::Snapshot::capture_in_sdk(link, Some(sdk)),
                None => crate::native_link::observe(link),
            }
            .map(Arc::new)
        };
        let Some(default) = self
            .default
            .as_ref()
            .filter(|_| *link == flux_codegen::NativeLink::default())
        else {
            return observe();
        };
        let mut cached = default.lock().expect("host link inputs poisoned");
        if let Some(snapshot) = cached.as_ref() {
            return Ok(Arc::clone(snapshot));
        }
        let snapshot = observe()?;
        *cached = Some(Arc::clone(&snapshot));
        Ok(snapshot)
    }
}

fn path(output: &Path) -> PathBuf {
    beside(output, ".host-fresh.json")
}

fn exports_path(output: &Path) -> PathBuf {
    beside(output, ".host-exports.json")
}

fn beside(output: &Path, suffix: &str) -> PathBuf {
    let mut name = output.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(crate) fn invalidate(output: &Path) -> Result<(), String> {
    for path in [exports_path(output), path(output)] {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether `output` is a macro host with a recorded export list.
pub(crate) fn is_macro_host(output: &Path) -> bool {
    exports_path(output).is_file()
}

/// The macros that the host at `output` exports, if a build recorded them.
/// They only describe the current sources while [`HostCache::is_fresh`] holds.
pub(crate) fn exports(output: &Path) -> Option<Vec<Export>> {
    serde_json::from_slice(&std::fs::read(exports_path(output)).ok()?).ok()
}

pub fn exports_stamp(output: &Path) -> Option<Stamp> {
    Stamp::settled_file(&exports_path(output))
}

pub(crate) fn record_exports(output: &Path, exports: &[Export]) -> Result<(), String> {
    let bytes = serde_json::to_vec(exports).map_err(|error| error.to_string())?;
    flux_metadata::flib::write_atomic(&exports_path(output), &bytes)
        .map_err(|error| error.to_string())
}

/// The sources that the record of a host names, one snapshot for each crate.
pub(crate) fn recorded_snapshots(output: &Path) -> Vec<Snapshot> {
    std::fs::read(path(output))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
        .into_iter()
        .flat_map(|record| record.snapshots)
        .filter_map(|bytes| Snapshot::from_bytes(&bytes.0).ok())
        .collect()
}

impl HostCache {
    /// Tests the one part of a prepared job's key that must be resolved again.
    /// The prepared request supplies the same compiler, configuration and paths.
    pub(crate) fn matches_link_inputs(
        &self,
        request: &CompileRequest<'_>,
        inputs: &LinkInputs,
    ) -> bool {
        let link = request.options.native_link(&request.native);
        inputs.matches(&link, &self.native)
    }

    pub(crate) fn new(
        request: &CompileRequest<'_>,
        generated: Option<(&str, &str)>,
        link_inputs: Option<&LinkInputs>,
    ) -> Result<Option<Self>, String> {
        // Arbitrary host expansion effects and native link resolution do not
        // have an input contract here. Keep those compilations conservative.
        if request.sources.is_empty()
            || request.sources.iter().any(|s| s.host_macros.is_some())
            || request.native != flux_codegen::NativeLink::default()
        {
            return Ok(None);
        }
        let current = std::env::current_dir().map_err(|error| error.to_string())?;
        if request.file.to_str().is_none()
            || request.output.to_str().is_none()
            || current.to_str().is_none()
            || request.sources.iter().any(|source| {
                source.file.to_str().is_none()
                    || source
                        .compilation_dir
                        .as_ref()
                        .is_some_and(|path| path.to_str().is_none())
                    || source
                        .package_identity
                        .as_ref()
                        .is_some_and(|(path, _, _)| path.to_str().is_none())
            })
        {
            return Ok(None);
        }
        let link = request.options.native_link(&request.native);
        let native = match link_inputs.map_or_else(
            || crate::native_link::Snapshot::capture(&link).map(Arc::new),
            |inputs| inputs.capture(&link),
        ) {
            Ok(snapshot) => snapshot,
            Err(_) => return Ok(None),
        };
        let mut e = Encoder::new();
        macro_rules! field {
            ($value:expr) => {
                $value.encode(&mut e).map_err(|error| error.to_string())?
            };
        }
        field!("FLUX-HOST-v3");
        field!(request.file.to_path_buf());
        field!(request.crate_name);
        field!(request.output.to_path_buf());
        field!(current);
        field!(request.options.optimize);
        field!(request.options.fast_build);
        field!(request.options.optimize_build_script);
        // A JIT image names the compiler that runs it.
        field!(
            (request.options.jit)
                .then(std::env::current_exe)
                .transpose()
                .map_err(|error| error.to_string())?
        );
        field!(matches!(
            request.object_options(generated.is_some()).optimization,
            flux_codegen::ObjectOptimization::CompactDebug
        ));
        field!(crate::backend_units::count(request.options.fast_build)?.get());
        field!(request.options.debug_assertions());
        field!(request.options.panic_strategy.as_str().to_owned());
        field!(
            flux_codegen::Target::host()
                .ok_or("unsupported host target")?
                .triple()
        );
        let builtin =
            flux_metadata::builtins::object_hash(request.options.optimized()).map(<[u8]>::to_vec);
        field!(builtin);
        field!(serde_json::to_vec(native.as_ref()).map_err(|error| error.to_string())?);
        field!(request.sources.len());
        for source in request.sources {
            field!(source.file);
            field!(source.name);
            field!(source.edition);
            field!(source.compilation_dir);
            field!(source.package_identity);
            field!(source.dependencies);
            field!(source.cfg.names);
            field!(source.cfg.values);
            field!(source.environment);
        }
        field!(generated.is_some());
        if let Some((wrapper, original)) = generated {
            field!(wrapper);
            field!(original);
        }
        Ok(Some(Self {
            key: flux_metadata::flib::digest(&e.into_bytes()).to_vec(),
            native,
        }))
    }

    pub(crate) fn is_fresh(&self, request: &CompileRequest<'_>) -> Result<bool, String> {
        crate::read_ahead::note(crate::read_ahead::Artifact::Host, request.output);
        let record_path = path(request.output);
        let stamps = crate::session::daemon_serving()
            .then(|| {
                Some((
                    Stamp::settled_file(&record_path)?,
                    Stamp::settled_file(request.output)?,
                ))
            })
            .flatten();
        if let Some((record, output)) = stamps {
            let previous = FRESH_HOSTS
                .lock()
                .expect("host proof cache poisoned")
                .get(request.output)
                .cloned();
            if previous.is_some_and(|previous| {
                previous.key == self.key
                    && previous.record == record
                    && previous.output == output
                    && std::env::current_dir().is_ok_and(|directory| {
                        previous
                            .snapshots
                            .iter()
                            .all(|snapshot| snapshot.request_is_current(&directory))
                    })
                    && previous.sources.is_current()
            }) {
                return Ok(true);
            }
        }
        let Ok(bytes) = std::fs::read(&record_path) else {
            return Ok(false);
        };
        let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
            return Ok(false);
        };
        if record.version != 1
            || record.key != self.key
            || record.snapshots.len() != request.sources.len()
            || crate::artifact_cache::hash_file(request.output).ok() != Some(record.output)
        {
            return Ok(false);
        }
        let mut snapshots = (stamps.is_some() && bytes.len() <= MAX_HOST_RECORD).then(Vec::new);
        for (bytes, source) in record.snapshots.iter().zip(request.sources) {
            let Ok(snapshot) = Snapshot::from_bytes(&bytes.0) else {
                return Ok(false);
            };
            if !snapshot.is_fresh(&self.key, &[], source.environment.as_ref())? {
                return Ok(false);
            }
            if let Some(snapshots) = &mut snapshots {
                snapshots.push(snapshot);
            }
        }
        if let (Some((record, output)), Some(snapshots)) = (stamps, snapshots)
            && Stamp::settled_file(&record_path) == Some(record)
            && Stamp::settled_file(request.output) == Some(output)
        {
            let sources = CheckedSources::capture(snapshots.iter());
            if sources.path_count() <= 2 * 1024 {
                let proof = Arc::new(FreshHost {
                    key: self.key.clone(),
                    record,
                    output,
                    snapshots,
                    sources,
                });
                let mut hosts = FRESH_HOSTS.lock().expect("host proof cache poisoned");
                if hosts.len() >= MAX_HOSTS && !hosts.contains_key(request.output) {
                    hosts.clear();
                }
                hosts.insert(request.output.to_owned(), proof);
            }
        }
        // The matching key already includes the native inputs this request
        // resolved in HostCache::new. Recording a newly linked executable
        // still checks its inputs again after linking.
        Ok(true)
    }

    pub(crate) fn record(
        &self,
        request: &CompileRequest<'_>,
        items: &flux_hir::ItemTree,
        generated: Option<&str>,
        consumed: Option<&flux_codegen::NativeLinkInputs>,
    ) -> Result<(), String> {
        // A JIT image is not linked and consumes nothing.
        if !self.native.is_fresh()
            || consumed.is_some_and(|consumed| !self.native.matches_consumed(consumed))
        {
            return Ok(());
        }
        // Source-level #[link] declarations also bypass the supported contract.
        if !items.native_libraries.is_empty() {
            return Ok(());
        }
        let mut snapshots = Vec::new();
        for source in request.sources {
            let mut matches = items.crates.iter().enumerate().filter(|(_, data)| {
                let module = &items.modules[data.root];
                data.root.into_raw() >= items.core.modules
                    && items
                        .files
                        .get(&module.file)
                        .is_some_and(|file| file.path == source.file)
            });
            let Some((index, _)) = matches.next() else {
                return Ok(());
            };
            if matches.next().is_some() {
                return Ok(());
            }
            let original = generated
                .filter(|_| source.file == request.file)
                .map(|text| (request.file, text));
            let Some(snapshot) = Snapshot::capture_generated(
                items,
                flux_hir::CrateId(index as u32),
                &self.key,
                original,
            )?
            else {
                return Ok(());
            };
            snapshots.push(HexBytes(snapshot.to_bytes()?));
        }
        let record = Record {
            version: 1,
            key: self.key.clone(),
            output: crate::artifact_cache::hash_file(request.output)?,
            snapshots,
        };
        flux_metadata::flib::write_atomic(
            &path(request.output),
            &serde_json::to_vec(&record).map_err(|e| e.to_string())?,
        )
        .map_err(|error| error.to_string())
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[test]
fn host_batch_rejects_changed_sdk_reexports_and_failed_resolution() {
    use std::fs;

    let sdk = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-batch-sdk"));
    let lib = sdk.path().join("usr/lib");
    fs::create_dir_all(&lib).unwrap();
    let system = lib.join("libSystem.tbd");
    fs::write(
        &system,
        "--- !tapi-tbd
tbd-version: 4
targets: [ arm64-macos ]
install-name: '/usr/lib/libSystem.B.dylib'
reexported-libraries:
  - targets: [ arm64-macos ]
    libraries: [ '/usr/lib/libChild.dylib' ]
",
    )
    .unwrap();
    let write_child = |symbol| {
        fs::write(
            lib.join("libChild.tbd"),
            format!(
                "--- !tapi-tbd
tbd-version: 4
targets: [ arm64-macos ]
install-name: '/usr/lib/libChild.dylib'
exports:
  - targets: [ arm64-macos ]
    weak-symbols: [ '{symbol}' ]
"
            ),
        )
        .unwrap();
    };
    let inputs = || {
        let mut inputs = LinkInputs::new(true);
        inputs.set_sdk(sdk.path().to_owned());
        inputs
    };
    let link = flux_codegen::NativeLink::default();
    write_child("_first");
    let previous = inputs().capture(&link).unwrap();
    let probe = || {
        inputs().probe_batch(4, |batch, workers| {
            assert_eq!(workers, 3);
            assert!(batch.matches(&link, &previous));
            Some(())
        })
    };
    assert_eq!(probe(), Some(()));
    write_child("_second");
    assert_eq!(probe(), None);
    let changed = inputs().capture(&link).unwrap();
    assert_eq!(
        inputs().probe_batch(4, |batch, _| {
            assert!(batch.matches(&link, &changed));
            batch.matches(&link, &previous).then_some(())
        }),
        None
    );
    fs::remove_file(system).unwrap();
    assert_eq!(probe(), None);
}
