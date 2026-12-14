//! Reuse of a host's replies between compiler runs.
//!
//! A reply is reused only for a host that flux proved cannot read anything
//! but its requests ([`Purity`]), and only when every request the host has
//! received since it started is the same as when the reply was recorded
//! ([`Chain`]). A host may keep state between requests, so a reply depends
//! on all of them, not only on the last.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use flux_metadata::flib::digest;

const MAGIC: &[u8; 8] = b"FLUXPMX1";
const VERDICT_VERSION: u32 = 1;

/// What flux proved about a host executable when it built it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purity {
    /// The host can read environment variables or its working directory,
    /// so its replies also depend on those.
    pub reads_environment: bool,
}

/// The file beside `executable` that records its [`Purity`].
fn verdict_path(executable: &Path) -> PathBuf {
    let mut name = executable.file_name().unwrap_or_default().to_owned();
    name.push(".reuse");
    executable.with_file_name(name)
}

/// Records that the host at `executable` only reads its requests, and
/// `purity.reads_environment` if it also reads its environment.
pub fn record_purity(executable: &Path, purity: Purity) -> Result<(), String> {
    let bytes = std::fs::read(executable).map_err(|error| error.to_string())?;
    let mut record = Vec::new();
    record.extend(MAGIC);
    record.extend(VERDICT_VERSION.to_le_bytes());
    record.extend(digest(&bytes));
    record.push(purity.reads_environment as u8);
    flux_metadata::flib::write_cache(&verdict_path(executable), &record)
        .map_err(|error| error.to_string())
}

/// Removes the record of an executable that is about to be replaced, or
/// that flux could not prove anything about.
pub fn forget_purity(executable: &Path) {
    let _ = std::fs::remove_file(verdict_path(executable));
}

/// The recorded [`Purity`] of the executable whose content hash is `hash`.
pub(super) fn purity(executable: &Path, hash: &[u8; 32]) -> Option<Purity> {
    let record = std::fs::read(verdict_path(executable)).ok()?;
    let rest = record.strip_prefix(MAGIC)?;
    let rest = rest.strip_prefix(&VERDICT_VERSION.to_le_bytes())?;
    let rest = rest.strip_prefix(hash)?;
    match rest {
        [0] => Some(Purity {
            reads_environment: false,
        }),
        [1] => Some(Purity {
            reads_environment: true,
        }),
        _ => None,
    }
}

/// Everything a pure host can learn from one request.
#[derive(Debug, Clone)]
pub(super) struct Request {
    pub(super) name: String,
    pub(super) attributes: Vec<u8>,
    pub(super) input: Vec<u8>,
    /// The call site and the mixed-site context, as the host sees them.
    pub(super) call: (u32, u32),
    pub(super) mixed_context: u32,
}

/// The identity of a host process and of every request it has received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Chain([u8; 32]);

impl Chain {
    /// A host that has received nothing: its executable, and what it can
    /// read without a request.
    pub(super) fn start(
        hash: &[u8; 32],
        purity: Purity,
        directory: &Path,
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Self {
        let mut bytes = Vec::new();
        bytes.extend(b"flux host chain 1");
        bytes.extend(hash);
        field(&mut bytes, directory.as_os_str().as_encoded_bytes());
        field(&mut bytes, &(environment.len() as u64).to_le_bytes());
        for (name, value) in environment {
            field(&mut bytes, name.as_bytes());
            field(&mut bytes, value.as_bytes());
        }
        bytes.push(purity.reads_environment as u8);
        if purity.reads_environment {
            // The child inherits this process's variables under the crate's.
            let mut inherited: Vec<_> = std::env::vars_os()
                .filter(|(name, _)| {
                    name.to_str()
                        .is_none_or(|name| !environment.contains_key(name))
                })
                .collect();
            inherited.sort();
            for (name, value) in inherited {
                field(&mut bytes, name.as_encoded_bytes());
                field(&mut bytes, value.as_encoded_bytes());
            }
        }
        Self(digest(&bytes))
    }

    /// The host after it also receives `request`.
    pub(super) fn then(self, request: &Request) -> Self {
        let mut bytes = Vec::with_capacity(
            96 + request.name.len() + request.attributes.len() + request.input.len(),
        );
        bytes.extend(self.0);
        field(&mut bytes, request.name.as_bytes());
        field(&mut bytes, &request.attributes);
        field(&mut bytes, &request.input);
        bytes.extend(request.call.0.to_le_bytes());
        bytes.extend(request.call.1.to_le_bytes());
        bytes.extend(request.mixed_context.to_le_bytes());
        Self(digest(&bytes))
    }
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_le_bytes());
    out.extend(bytes);
}

struct Entry {
    reply: Vec<u8>,
    /// When a run last used the entry, in seconds since the Unix epoch.
    used: u64,
    /// This run used it.
    touched: bool,
}

/// The replies recorded for one host executable and invocation crate.
pub(super) struct Store {
    path: PathBuf,
    hash: [u8; 32],
    entries: HashMap<[u8; 32], Entry>,
    changed: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens the replies of the executable with content `hash`. A file that
    /// is missing, damaged or of another executable holds none.
    pub(super) fn open(
        executable: &Path,
        hash: &[u8; 32],
        directory: &Path,
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Self {
        // One file per invocation package, so its targets share replies.
        let mut name = Vec::new();
        field(&mut name, directory.as_os_str().as_encoded_bytes());
        for key in ["CARGO_PKG_NAME", "CARGO_PKG_VERSION", "CARGO_MANIFEST_DIR"] {
            field(
                &mut name,
                environment.get(key).map_or(&[][..], |v| v.as_bytes()),
            );
        }
        let name: String = digest(&name)[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = executable.with_file_name(format!("expansions-{name}"));
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|bytes| Self::decode(&bytes, hash))
            .unwrap_or_default();
        Self {
            path,
            hash: *hash,
            entries,
            changed: false,
        }
    }

    fn decode(bytes: &[u8], hash: &[u8; 32]) -> Option<HashMap<[u8; 32], Entry>> {
        let (body, sum) = bytes.split_last_chunk::<32>()?;
        if digest(body) != *sum {
            return None;
        }
        let rest = body.strip_prefix(MAGIC)?.strip_prefix(hash)?;
        let (count, mut rest) = rest.split_first_chunk::<4>()?;
        let mut entries = HashMap::new();
        for _ in 0..u32::from_le_bytes(*count) {
            let (key, after) = rest.split_first_chunk::<32>()?;
            let (used, after) = after.split_first_chunk::<8>()?;
            let (len, after) = after.split_first_chunk::<8>()?;
            let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
            let (reply, after) = after.split_at_checked(len)?;
            entries.insert(
                *key,
                Entry {
                    reply: reply.to_vec(),
                    used: u64::from_le_bytes(*used),
                    touched: false,
                },
            );
            rest = after;
        }
        rest.is_empty().then_some(entries)
    }

    /// The reply recorded for a host in state `chain`.
    pub(super) fn get(&mut self, chain: Chain) -> Option<&[u8]> {
        let entry = self.entries.get_mut(&chain.0)?;
        entry.touched = true;
        Some(&entry.reply)
    }

    pub(super) fn insert(&mut self, chain: Chain, reply: Vec<u8>) {
        self.changed = true;
        self.entries.insert(
            chain.0,
            Entry {
                reply,
                used: 0,
                touched: true,
            },
        );
    }

    /// Forgets every reply: the host did not repeat one of them.
    pub(super) fn clear(&mut self) {
        self.changed |= !self.entries.is_empty();
        self.entries.clear();
    }

    /// Writes the replies this run used, and older ones while they take at
    /// most three times as much room, so the targets and profiles of one
    /// package do not evict each other.
    pub(super) fn save(&mut self) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let mut kept: Vec<_> = self
            .entries
            .iter()
            .map(|(key, entry)| (key, entry, if entry.touched { now } else { entry.used }))
            .collect();
        kept.sort_by(|a, b| (b.1.touched, b.2, b.0).cmp(&(a.1.touched, a.2, a.0)));
        let touched: usize = kept
            .iter()
            .filter(|(_, entry, _)| entry.touched)
            .map(|(_, entry, _)| entry.reply.len())
            .sum();
        let limit = touched.saturating_mul(4).max(1 << 20);
        let mut size = 0;
        kept.retain(|(_, entry, _)| {
            size += entry.reply.len();
            entry.touched || size <= limit
        });
        let mut bytes = Vec::with_capacity(size + kept.len() * 48 + 76);
        bytes.extend(MAGIC);
        bytes.extend(self.hash);
        bytes.extend((kept.len() as u32).to_le_bytes());
        for (key, entry, used) in kept {
            bytes.extend(key);
            bytes.extend(used.to_le_bytes());
            bytes.extend((entry.reply.len() as u64).to_le_bytes());
            bytes.extend(&entry.reply);
        }
        let sum = digest(&bytes);
        bytes.extend(sum);
        // A failed write only loses reuse.
        let _ = flux_metadata::flib::write_cache(&self.path, &bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(input: &[u8]) -> Request {
        Request {
            name: "Derive".into(),
            attributes: Vec::new(),
            input: input.to_vec(),
            call: (1 << 31, (1 << 31) + 4),
            mixed_context: 1,
        }
    }

    #[test]
    fn a_chain_depends_on_every_request_and_on_their_order() {
        let pure = Purity {
            reads_environment: false,
        };
        let environment = Default::default();
        let start = Chain::start(&[7; 32], pure, Path::new("/crate"), &environment);
        let (a, b) = (request(b"a"), request(b"b"));
        assert_eq!(start.then(&a).then(&b), start.then(&a).then(&b));
        assert_ne!(start.then(&a).then(&b), start.then(&b).then(&a));
        assert_ne!(start.then(&a), start.then(&a).then(&a));
        // A field boundary is part of the request.
        let mut split = request(b"");
        split.attributes = b"a".to_vec();
        assert_ne!(start.then(&a), start.then(&split));
        // Another executable, directory or crate environment is another host.
        assert_ne!(
            start,
            Chain::start(&[8; 32], pure, Path::new("/crate"), &environment)
        );
        assert_ne!(
            start,
            Chain::start(&[7; 32], pure, Path::new("/other"), &environment)
        );
        let named = [("CARGO_PKG_NAME".to_owned(), "x".to_owned())].into();
        assert_ne!(
            start,
            Chain::start(&[7; 32], pure, Path::new("/crate"), &named)
        );
    }

    #[test]
    fn a_store_survives_a_save_and_rejects_another_executable_or_damage() {
        let directory = std::env::temp_dir().join(format!(
            "flux-expansion-store-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("host");
        let environment = Default::default();
        let pure = Purity {
            reads_environment: false,
        };
        let chain =
            Chain::start(&[1; 32], pure, Path::new("/crate"), &environment).then(&request(b"a"));
        let mut store = Store::open(&executable, &[1; 32], Path::new("/crate"), &environment);
        assert!(store.get(chain).is_none());
        store.insert(chain, b"reply".to_vec());
        store.save();
        let path = store.path.clone();

        let mut again = Store::open(&executable, &[1; 32], Path::new("/crate"), &environment);
        assert_eq!(again.get(chain), Some(&b"reply"[..]));
        let mut other = Store::open(&executable, &[2; 32], Path::new("/crate"), &environment);
        assert!(other.get(chain).is_none());

        let mut bytes = std::fs::read(&path).unwrap();
        let middle = bytes.len() - 40;
        bytes[middle] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        let mut damaged = Store::open(&executable, &[1; 32], Path::new("/crate"), &environment);
        assert!(damaged.get(chain).is_none());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn purity_is_recorded_for_one_executable_content() {
        let directory = std::env::temp_dir().join(format!(
            "flux-expansion-purity-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("host");
        std::fs::write(&executable, b"first").unwrap();
        assert_eq!(purity(&executable, &digest(b"first")), None);
        let recorded = Purity {
            reads_environment: true,
        };
        record_purity(&executable, recorded).unwrap();
        assert_eq!(purity(&executable, &digest(b"first")), Some(recorded));
        // A replaced executable has no record until flux analyzes it.
        assert_eq!(purity(&executable, &digest(b"second")), None);
        forget_purity(&executable);
        assert_eq!(purity(&executable, &digest(b"first")), None);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
