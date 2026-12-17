//! Fluxlib host descriptors. Files remain external and are checked before execution.

use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flux_hir::flib::{Decode, Decoder, Encode, Encoder};
use flux_syntax::Edition;

use flux_hir::{ProcMacroExpander, ProcMacroResolver};
use flux_metadata::flib::digest;
use flux_metadata::flib::executable::Stamp;
use flux_metadata::flib::observation::{Moment, Observed};

use super::local::SessionProtocol;
use super::{Catalog, CatalogState, Host, Reply, SUPPORTED_COMMIT, Service, TIMEOUT, Task};

const MAGIC: &[u8] = b"FLUXPM01";
const LOCAL_PROTOCOL: &str = "FPM1";
const LOCAL_SESSION_PROTOCOL: &str = "FPM-SESSION1";
const LOCAL_PIPE_PROTOCOL: &str = "FPM-SESSION2";
const LEGACY_RUSTC_HOST: u8 = 1;
const RUSTC_HOST_WITH_EDITION: u8 = 2;

#[derive(Debug, Clone)]
pub(super) struct FileIdentity {
    path: PathBuf,
    hash: [u8; 32],
}
impl FileIdentity {
    fn capture(path: &Path) -> Result<Self, String> {
        let path = path.canonicalize().map_err(|e| {
            format!(
                "cannot locate procedural macro host {}: {e}",
                path.display()
            )
        })?;
        let hash = hash_file(&path)
            .map_err(|e| format!("cannot read procedural macro host {}: {e}", path.display()))?;
        Ok(Self { path, hash })
    }
    /// Checks that the file still has the recorded content. A file is hashed
    /// once per process; later checks compare its stat fields, which change
    /// whenever the file is written or replaced.
    fn verify(&self) -> Result<(), String> {
        let hash = hash_file(&self.path).map_err(|e| {
            format!(
                "cannot read procedural macro host {}: {e}; rebuild artifact",
                self.path.display()
            )
        })?;
        if hash != self.hash {
            return Err(format!(
                "procedural macro host changed: {}; rebuild artifact",
                self.path.display()
            ));
        }
        Ok(())
    }
    fn encode(&self, e: &mut Encoder) -> Result<(), String> {
        self.path.encode(e).map_err(|e| e.to_string())?;
        self.hash.as_slice().encode(e).map_err(|e| e.to_string())
    }
    fn decode(d: &mut Decoder<'_>) -> Result<Self, String> {
        let path = PathBuf::decode(d).map_err(|e| e.to_string())?;
        if !path.is_absolute() {
            return Err("procedural macro host path must be absolute".into());
        }
        let hash = Vec::<u8>::decode(d)
            .map_err(|e| e.to_string())?
            .try_into()
            .map_err(|_| "invalid procedural macro host hash")?;
        Ok(Self { path, hash })
    }
}

const MAX_HASHED_FILES: usize = 1024;

/// Host files hashed by this process, with the stat fields seen while hashing.
static HASHED: Mutex<flux_metadata::flib::BoundedCache<PathBuf, (Stamp, [u8; 32])>> =
    Mutex::new(flux_metadata::flib::BoundedCache::new(MAX_HASHED_FILES));

/// In-memory cache occupancy for procedural macro host resolution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hashed_files: usize,
    pub rustc_exports: usize,
}

/// Clears the bounded in-memory procedural macro host caches.
pub fn clear_caches() {
    HASHED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    RECENT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    RUSTC_EXPORTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

/// Returns current in-memory cache sizes for procedural macro hosts.
pub fn cache_stats() -> CacheStats {
    let hashed_files = HASHED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len();
    let rustc_exports = RUSTC_EXPORTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len();
    CacheStats {
        hashed_files,
        rustc_exports,
    }
}

/// The SHA-256 of `path`, reusing this process's earlier hash while every stat
/// field (device, inode, size, modification and change times) is unchanged.
fn hash_file(path: &Path) -> std::io::Result<[u8; 32]> {
    static OBSERVED: Observed<[u8; 32]> = Observed::new();
    let stamp = Stamp::of(&std::fs::metadata(path)?);
    if let Some(hash) = Moment::of(stamp).and_then(|moment| OBSERVED.get(moment)) {
        return Ok(hash);
    }
    let mut hashed = HASHED.lock().expect("host hash cache poisoned");
    if let Some((seen, hash)) = hashed.get(path)
        && *seen == stamp
    {
        return Ok(*hash);
    }
    drop(hashed);
    let mut file = std::fs::File::open(path)?;
    let before = Stamp::of(&file.metadata()?);
    let (settled, moment) = (before.settled(), Moment::of(before));
    let recent = recent_contents(path);
    let hash = match &recent {
        Some(recent) if has_contents(&mut file, &recent.0)? => recent.1,
        _ => {
            let mut bytes = Vec::new();
            file.rewind()?;
            file.read_to_end(&mut bytes)?;
            let hash = digest(&bytes);
            if !settled && moment.is_none() {
                keep_recent(path, bytes, hash);
            }
            hash
        }
    };
    // A file written while it was read is hashed again on the next check. One
    // written so recently that another write could keep its stamp is read
    // again by the next request.
    if Stamp::of(&file.metadata()?) == before {
        if let Some(moment) = moment {
            OBSERVED.insert(moment, hash);
        } else if settled {
            HASHED
                .lock()
                .expect("host hash cache poisoned")
                .insert(path.to_owned(), (before, hash));
            forget_recent(path);
        }
    }
    Ok(hash)
}

/// What a file held when it was hashed, and the hash.
type Contents = Arc<(Vec<u8>, [u8; 32])>;

/// Hosts whose stamp says nothing yet, because they were written moments ago.
/// Each expansion reads such a host before and after it runs, and compares what
/// it reads, which is faster than another hash.
static RECENT: Mutex<Vec<(PathBuf, Contents)>> = Mutex::new(Vec::new());

/// A build compiles a few hosts at once, and each stays for two seconds.
const MAX_RECENT_HOSTS: usize = 8;

fn recent_contents(path: &Path) -> Option<Contents> {
    let recent = RECENT.lock().expect("recent host cache poisoned");
    let (_, contents) = recent.iter().find(|(kept, _)| kept == path)?;
    Some(Arc::clone(contents))
}

fn forget_recent(path: &Path) {
    RECENT
        .lock()
        .expect("recent host cache poisoned")
        .retain(|(kept, _)| kept != path);
}

fn keep_recent(path: &Path, bytes: Vec<u8>, hash: [u8; 32]) {
    forget_recent(path);
    let mut recent = RECENT.lock().expect("recent host cache poisoned");
    if recent.len() == MAX_RECENT_HOSTS {
        recent.remove(0);
    }
    recent.push((path.to_owned(), Arc::new((bytes, hash))));
}

/// Whether `file`, read from its start to its end, holds exactly `expected`.
fn has_contents(file: &mut std::fs::File, mut expected: &[u8]) -> std::io::Result<bool> {
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if read == 0 {
            return Ok(expected.is_empty());
        }
        match expected.split_at_checked(read) {
            Some((same, rest)) if same == &buffer[..read] => expected = rest,
            _ => return Ok(false),
        }
    }
}

/// Hashes a host now so that this process finds its identity later.
pub fn read_ahead(path: &Path) {
    if let Ok(path) = path.canonicalize() {
        let _ = hash_file(&path);
    }
}

#[derive(Debug, Clone)]
pub(super) enum HostIdentity {
    Local {
        executable: FileIdentity,
        session: Option<SessionProtocol>,
    },
    Rustc {
        server: FileIdentity,
        dylib: FileIdentity,
        edition: Option<Edition>,
    },
}
impl HostIdentity {
    pub(super) fn local(path: &Path) -> Result<Self, String> {
        Ok(Self::Local {
            executable: FileIdentity::capture(path)?,
            session: Some(SessionProtocol::Pipe),
        })
    }
    pub(super) fn rustc(server: &Path, dylib: &Path, edition: Edition) -> Result<Self, String> {
        Ok(Self::Rustc {
            server: FileIdentity::capture(server)?,
            dylib: FileIdentity::capture(dylib)?,
            edition: Some(edition),
        })
    }
    pub(super) fn local_path(&self) -> &Path {
        match self {
            Self::Local { executable, .. } => &executable.path,
            Self::Rustc { .. } => unreachable!("local host identity"),
        }
    }
    /// The SHA-256 of the local host executable.
    pub(super) fn local_hash(&self) -> &[u8; 32] {
        match self {
            Self::Local { executable, .. } => &executable.hash,
            Self::Rustc { .. } => unreachable!("local host identity"),
        }
    }
    pub(super) fn rustc_paths(&self) -> (&Path, &Path, Option<Edition>) {
        match self {
            Self::Rustc {
                server,
                dylib,
                edition,
            } => (&server.path, &dylib.path, *edition),
            Self::Local { .. } => unreachable!("rustc host identity"),
        }
    }
    pub(super) fn verify(&self) -> Result<(), String> {
        match self {
            Self::Local { executable, .. } => executable.verify(),
            Self::Rustc { server, dylib, .. } => {
                server.verify()?;
                dylib.verify()
            }
        }
    }
    fn encode_identity(&self, e: &mut Encoder) -> Result<(), String> {
        MAGIC.encode(e).map_err(|e| e.to_string())?;
        std::env::consts::ARCH
            .encode(e)
            .map_err(|e| e.to_string())?;
        std::env::consts::OS.encode(e).map_err(|e| e.to_string())?;
        match self {
            Self::Local {
                executable,
                session,
            } => {
                0u8.encode(e).map_err(|e| e.to_string())?;
                let protocol = match session {
                    None => LOCAL_PROTOCOL,
                    Some(SessionProtocol::Marker) => LOCAL_SESSION_PROTOCOL,
                    Some(SessionProtocol::Pipe) => LOCAL_PIPE_PROTOCOL,
                };
                protocol.encode(e).map_err(|e| e.to_string())?;
                executable.encode(e)
            }
            Self::Rustc {
                server,
                dylib,
                edition,
            } => {
                let kind = if edition.is_some() {
                    RUSTC_HOST_WITH_EDITION
                } else {
                    LEGACY_RUSTC_HOST
                };
                kind.encode(e).map_err(|e| e.to_string())?;
                SUPPORTED_COMMIT.encode(e).map_err(|e| e.to_string())?;
                server.encode(e)?;
                dylib.encode(e)?;
                if let Some(edition) = edition {
                    edition.encode(e).map_err(|error| error.to_string())?;
                }
                Ok(())
            }
        }
    }
    pub(super) fn descriptor(&self, name: &str) -> Result<Vec<u8>, String> {
        let mut e = Encoder::new();
        self.encode_identity(&mut e)?;
        name.encode(&mut e).map_err(|e| e.to_string())?;
        Ok(e.into_bytes())
    }
    fn decode(bytes: &[u8]) -> Result<(Self, String), String> {
        let mut d = Decoder::new(bytes);
        if Vec::<u8>::decode(&mut d).map_err(|e| e.to_string())? != MAGIC {
            return Err("invalid procedural macro host descriptor".into());
        }
        let arch = String::decode(&mut d).map_err(|e| e.to_string())?;
        let os = String::decode(&mut d).map_err(|e| e.to_string())?;
        if arch != std::env::consts::ARCH || os != std::env::consts::OS {
            return Err("procedural macro host platform mismatch".into());
        }
        let kind = u8::decode(&mut d).map_err(|e| e.to_string())?;
        let protocol = String::decode(&mut d).map_err(|e| e.to_string())?;
        let identity = match kind {
            0 => {
                let session = match protocol.as_str() {
                    LOCAL_PROTOCOL => None,
                    LOCAL_SESSION_PROTOCOL => Some(SessionProtocol::Marker),
                    LOCAL_PIPE_PROTOCOL => Some(SessionProtocol::Pipe),
                    _ => return Err("unsupported procedural macro host protocol".into()),
                };
                Self::Local {
                    executable: FileIdentity::decode(&mut d)?,
                    session,
                }
            }
            LEGACY_RUSTC_HOST | RUSTC_HOST_WITH_EDITION if protocol == SUPPORTED_COMMIT => {
                let server = FileIdentity::decode(&mut d)?;
                let dylib = FileIdentity::decode(&mut d)?;
                let edition = if kind == RUSTC_HOST_WITH_EDITION {
                    Some(Edition::decode(&mut d).map_err(|error| error.to_string())?)
                } else {
                    None
                };
                Self::Rustc {
                    server,
                    dylib,
                    edition,
                }
            }
            _ => return Err("unsupported procedural macro host protocol".into()),
        };
        let name = String::decode(&mut d).map_err(|e| e.to_string())?;
        if name.is_empty() {
            return Err("empty procedural macro export name".into());
        }
        d.finish().map_err(|e| e.to_string())?;
        Ok((identity, name))
    }
}

/// One compilation graph's restored host catalogs. Exports share host state,
/// while independent resolvers never share a compiler process or environment.
#[derive(Default)]
pub struct FlibHostResolver {
    catalogs: Mutex<BTreeMap<Vec<u8>, Arc<Catalog>>>,
    local_catalogs: Mutex<BTreeMap<Vec<u8>, Arc<super::local::Catalog>>>,
}

const MAX_RUSTC_EXPORTS: usize = 512;

type ExportList = [(String, super::protocol::ProcMacroKind)];
type ExportSlot = Arc<Mutex<Option<Arc<ExportList>>>>;
static RUSTC_EXPORTS: Mutex<flux_metadata::flib::BoundedCache<Vec<u8>, ExportSlot>> =
    Mutex::new(flux_metadata::flib::BoundedCache::new(MAX_RUSTC_EXPORTS));

const MAX_EXPORT_RECORD: usize = 1024 * 1024;

fn read_exports(path: &Path, identity: &[u8; 32]) -> Option<Arc<ExportList>> {
    let mut record = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_EXPORT_RECORD as u64 + 1)
        .read_to_end(&mut record)
        .ok()?;
    if record.len() > MAX_EXPORT_RECORD || record.get(..32)? != identity {
        return None;
    }
    let payload = record.get(64..)?;
    if record.get(32..64)? != digest(payload) {
        return None;
    }
    serde_json::from_slice::<Vec<_>>(payload)
        .ok()
        .map(Arc::from)
}

fn record_exports(path: &Path, identity: &[u8; 32], exports: &ExportList) {
    if let Ok(payload) = serde_json::to_vec(exports)
        && payload.len() <= MAX_EXPORT_RECORD - 64
    {
        let mut record = Vec::with_capacity(64 + payload.len());
        record.extend_from_slice(identity);
        record.extend_from_slice(&digest(&payload));
        record.extend_from_slice(&payload);
        let _ = flux_metadata::flib::write_cache(path, &record);
    }
}

/// Reuse the checked export list for identical host files in this driver
/// process. Each resolver still owns its own expansion processes.
pub(super) fn rustc_exports(
    identity: &HostIdentity,
    catalog: &Catalog,
    disk_cache: Option<&Path>,
) -> Result<Arc<ExportList>, String> {
    let (server, dylib, _) = identity.rustc_paths();
    let mut key = Encoder::new();
    identity.encode_identity(&mut key)?;
    let key = key.into_bytes();
    let disk_key = disk_cache.map(|_| digest(&key));
    let slot = RUSTC_EXPORTS
        .lock()
        .expect("proc-macro export cache poisoned")
        .get_or_insert_with(key, ExportSlot::default)
        .clone();
    let mut cached = slot.lock().expect("proc-macro export list poisoned");
    identity.verify()?;
    if let Some(exports) = &*cached {
        return Ok(exports.clone());
    }
    if let Some((path, key)) = disk_cache.zip(disk_key.as_ref())
        && let Some(exports) = read_exports(path, key)
    {
        *cached = Some(exports.clone());
        return Ok(exports);
    }
    // The first invocation in this graph can adopt the process used to
    // discover the exports. No other graph shares that process.
    let mut state = catalog
        .processes
        .lock()
        .expect("proc-macro catalog poisoned");
    let service = state
        .idle
        .get_or_insert_with(|| Service::start(server.to_owned(), TIMEOUT));
    let exports: Arc<ExportList> =
        match flux_metadata::flib::time("proc-macro export list", || {
            service.submit(Task::List(dylib.to_owned()))
        })? {
            Reply::List(exports) => Arc::from(exports),
            _ => return Err("unexpected proc-macro export list".into()),
        };
    identity.verify()?;
    if let Some((path, key)) = disk_cache.zip(disk_key.as_ref()) {
        record_exports(path, key, &exports);
    }
    *cached = Some(Arc::clone(&exports));
    Ok(exports)
}
impl std::fmt::Debug for FlibHostResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlibHostResolver").finish_non_exhaustive()
    }
}
impl ProcMacroResolver for FlibHostResolver {
    fn resolve(&self, bytes: &[u8]) -> Result<Arc<dyn ProcMacroExpander>, String> {
        let (identity, name) = HostIdentity::decode(bytes)?;
        let mut key = Encoder::new();
        identity.encode_identity(&mut key)?;
        let key = key.into_bytes();
        if let HostIdentity::Local { session, .. } = &identity {
            identity.verify()?;
            let catalog = session.map(|protocol| {
                self.local_catalogs
                    .lock()
                    .expect("local proc-macro resolver poisoned")
                    .entry(key)
                    .or_insert_with(|| Arc::new(super::local::Catalog::new(protocol)))
                    .clone()
            });
            return Ok(super::local::restore_host(identity, name, catalog));
        }
        let (server, dylib, edition) = identity.rustc_paths();
        let mut catalogs = self.catalogs.lock().expect("proc-macro resolver poisoned");
        let catalog = match catalogs.get(&key) {
            Some(catalog) => catalog.clone(),
            None => {
                let catalog = Arc::new(Catalog {
                    server: server.to_owned(),
                    processes: Mutex::new(CatalogState {
                        idle: None,
                        crates: Default::default(),
                    }),
                });
                catalogs.insert(key, catalog.clone());
                catalog
            }
        };
        drop(catalogs);
        let exports = rustc_exports(&identity, &catalog, None)?;
        if !exports.iter().any(|(export, _)| export == &name) {
            return Err(format!(
                "procedural macro export `{name}` is not present in host"
            ));
        }
        Ok(Arc::new(Host {
            catalog,
            dylib: dylib.to_owned(),
            name,
            edition,
            identity,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_records_require_matching_identity_and_contents() {
        use super::super::protocol::ProcMacroKind;

        let directory =
            std::env::temp_dir().join(format!("flux-export-record-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("exports");
        let key = digest(b"server and dylib identity");
        let exports = [("test_macro".to_owned(), ProcMacroKind::Bang)];
        record_exports(&path, &key, &exports);
        assert_eq!(&*read_exports(&path, &key).unwrap(), &exports);
        assert!(read_exports(&path, &digest(b"different dylib identity")).is_none());

        let mut record = std::fs::read(&path).unwrap();
        let byte = record[64..].iter_mut().find(|b| **b == b't').unwrap();
        *byte = b'b';
        std::fs::write(&path, &record).unwrap();
        assert!(read_exports(&path, &key).is_none());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn original_rustc_schema_descriptor_remains_readable() {
        let mut e = Encoder::new();
        MAGIC.to_vec().encode(&mut e).unwrap();
        std::env::consts::ARCH.encode(&mut e).unwrap();
        std::env::consts::OS.encode(&mut e).unwrap();
        1u8.encode(&mut e).unwrap();
        "58cf8f9c35b355199727627d07ae34a4e2846d67"
            .encode(&mut e)
            .unwrap();
        for name in ["/reviewed/old/server", "/reviewed/old/macro.dylib"] {
            PathBuf::from(name).encode(&mut e).unwrap();
            [7u8; 32].as_slice().encode(&mut e).unwrap();
        }
        "identity".encode(&mut e).unwrap();
        let bytes = e.into_bytes();
        let (identity, name) = HostIdentity::decode(&bytes).unwrap();
        assert_eq!(name, "identity");
        assert_eq!(identity.rustc_paths().2, None);
        assert_eq!(identity.descriptor(&name).unwrap(), bytes);

        let HostIdentity::Rustc { server, dylib, .. } = identity else {
            panic!("expected a rustc macro host");
        };
        let identity = HostIdentity::Rustc {
            server,
            dylib,
            edition: Some(Edition::E2021),
        };
        let bytes = identity.descriptor(&name).unwrap();
        let (identity, name) = HostIdentity::decode(&bytes).unwrap();
        assert_eq!(name, "identity");
        assert_eq!(identity.rustc_paths().2, Some(Edition::E2021));
    }

    #[test]
    fn host_hash_follows_rewrites_of_the_same_size() {
        let directory = std::env::temp_dir().join(format!("flux-host-hash-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("host");
        std::fs::write(&path, b"first").unwrap();
        let identity = FileIdentity::capture(&path).unwrap();
        assert!(identity.verify().is_ok());
        assert!(identity.verify().is_ok());
        // Same size, written immediately: the change time may share a clock
        // tick with the first write, so the cache must not hide the change.
        std::fs::write(&path, b"other").unwrap();
        let error = identity.verify().unwrap_err();
        assert!(error.contains("host changed"), "{error}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// A host written moments ago is compared with what was hashed. A change
    /// at either end, a longer file and a shorter one all count.
    #[test]
    fn a_recent_host_is_compared_in_full() {
        let directory =
            std::env::temp_dir().join(format!("flux-host-recent-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("host");
        let original: Vec<u8> = (0..600_000u32).map(|byte| byte as u8).collect();
        std::fs::write(&path, &original).unwrap();
        let identity = FileIdentity::capture(&path).unwrap();
        let changed = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = original.clone();
            edit(&mut bytes);
            bytes
        };
        for bytes in [
            changed(&|bytes| bytes[0] ^= 1),
            changed(&|bytes| *bytes.last_mut().unwrap() ^= 1),
            changed(&|bytes| bytes.push(0)),
            changed(&|bytes| bytes.truncate(256 * 1024)),
            Vec::new(),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            assert!(identity.verify().is_err(), "{} bytes", bytes.len());
            // The changed contents are the recent ones now.
            assert!(identity.verify().is_err(), "{} bytes", bytes.len());
            std::fs::write(&path, &original).unwrap();
            identity.verify().unwrap();
            identity.verify().unwrap();
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
