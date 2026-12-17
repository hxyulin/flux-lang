//! Compiled units that the whole programs of one output directory share.
//!
//! Executables of a package repeat most of what they take from libraries.
//! A unit's object is stored under its key, which covers everything the unit
//! contains, so a program finds the units that another one compiled, in this
//! build or in an earlier one. Programs that compile at the same time divide
//! the units they have in common.
//!
//! Each program leaves a list of its units. When the last program of a
//! process is done with a directory, the objects that no list names go.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use flux_metadata::flib;

type Key = [u8; 32];

/// The stores that programs of this process are using.
static OPEN: Mutex<Option<HashMap<PathBuf, Open>>> = Mutex::new(None);

#[derive(Default)]
struct Open {
    programs: usize,
    /// Whether a program replaced its list, so that objects may be unused.
    changed: bool,
    /// The units that a program of this process compiles or has compiled.
    claimed: HashMap<Key, Arc<Claimed>>,
}

fn open_stores() -> MutexGuard<'static, Option<HashMap<PathBuf, Open>>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A unit that one program compiles for all of them.
#[derive(Default)]
struct Claimed {
    /// `None` until the unit is compiled or its program gave up. Without an
    /// object, the compile failed.
    done: Mutex<Option<Result<Compiled, ()>>>,
    finished: Condvar,
}

/// Where the object of a compiled unit is.
#[derive(Clone)]
enum Compiled {
    Stored,
    /// It could not be written.
    Memory(Arc<Vec<u8>>),
}

impl Claimed {
    fn finish(&self, result: Result<Compiled, ()>) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        if done.is_none() {
            *done = Some(result);
            self.finished.notify_all();
        }
    }
}

/// One program's use of a store.
pub(super) struct Store {
    directory: PathBuf,
    list: PathBuf,
}

/// What a program does about a unit that is not stored.
pub(super) enum Claim {
    /// It compiles the unit and has to [`Pending::finish`] it.
    Compile(Pending),
    /// Another program compiles it.
    Wait(Waiting),
}

/// A unit that this program promised to compile.
pub(super) struct Pending {
    path: PathBuf,
    claimed: Arc<Claimed>,
}

/// A unit that another program promised to compile.
pub(super) struct Waiting {
    path: PathBuf,
    claimed: Arc<Claimed>,
}

impl Store {
    /// Opens the store for the executable at `output`.
    pub(super) fn open(output: &Path) -> std::io::Result<Self> {
        let name = output.file_name().unwrap_or_default();
        // No crate or target has a name that starts with a period.
        let directory = output.with_file_name(".backend-units");
        std::fs::create_dir_all(&directory)?;
        let mut list = name.to_owned();
        list.push(".units");
        let list = directory.join(list);
        let mut stores = open_stores();
        let stores = stores.get_or_insert_default();
        stores.entry(directory.clone()).or_default().programs += 1;
        Ok(Self { directory, list })
    }

    fn path(&self, key: &Key) -> PathBuf {
        let mut name = String::with_capacity(66);
        for byte in key {
            use std::fmt::Write;
            write!(name, "{byte:02x}").expect("strings take any text");
        }
        name.push_str(".o");
        self.directory.join(name)
    }

    /// The stored object of the unit with `key`.
    pub(super) fn read(&self, key: &Key) -> Option<Vec<u8>> {
        read(&self.path(key))
    }

    /// Decides who compiles the unit with `key`, which is not stored.
    pub(super) fn claim(&self, key: Key) -> Claim {
        let path = self.path(&key);
        let mut stores = open_stores();
        let open = stores.get_or_insert_default().entry(self.directory.clone());
        match open.or_default().claimed.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => Claim::Wait(Waiting {
                path,
                claimed: Arc::clone(entry.get()),
            }),
            std::collections::hash_map::Entry::Vacant(entry) => Claim::Compile(Pending {
                path,
                claimed: Arc::clone(entry.insert(Arc::default())),
            }),
        }
    }

    /// Records the units of the program in place of those of its last build.
    pub(super) fn keep(&self, keys: &[Key]) {
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        let list = keys.as_flattened();
        if std::fs::read(&self.list).is_ok_and(|old| old == list) {
            return;
        }
        // Without a list, the next build may compile the units again.
        let _ = flib::write_cache(&self.list, list);
        if let Some(open) = open_stores()
            .as_mut()
            .and_then(|stores| stores.get_mut(&self.directory))
        {
            open.changed = true;
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let mut stores = open_stores();
        let Some(stores) = stores.as_mut() else {
            return;
        };
        let Some(open) = stores.get_mut(&self.directory) else {
            return;
        };
        open.programs -= 1;
        // Objects that a program has written and not listed yet look unused,
        // so only the last one removes any. Its link does not wait for that.
        if open.programs == 0 {
            let changed = open.changed;
            stores.remove(&self.directory);
            if changed {
                let directory = std::mem::take(&mut self.directory);
                let pruner = std::thread::Builder::new()
                    .name("flux unit store".into())
                    .spawn(move || prune_closed(&directory));
                // Without a thread, the next change removes the objects.
                if let Ok(pruner) = pruner {
                    super::add_cache_writer(pruner);
                }
            }
        }
    }
}

impl Pending {
    /// Stores the object and hands it to the programs that wait for it.
    pub(super) fn finish(self, object: &[u8]) {
        let mut bytes = Vec::with_capacity(object.len() + 32);
        bytes.extend_from_slice(object);
        bytes.extend_from_slice(blake3::hash(object).as_bytes());
        let compiled = match flib::write_cache(&self.path, &bytes) {
            Ok(()) => Compiled::Stored,
            Err(error) => {
                eprintln!("warning: cannot cache backend unit: {error}");
                bytes.truncate(object.len());
                Compiled::Memory(Arc::new(bytes))
            }
        };
        self.claimed.finish(Ok(compiled));
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // Nobody may wait for a unit whose compile failed or never started.
        self.claimed.finish(Err(()));
    }
}

impl Waiting {
    /// Waits for the object. `None` if it could not be compiled or read.
    pub(super) fn object(self) -> Option<Vec<u8>> {
        let done = self
            .claimed
            .done
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let done = self
            .claimed
            .finished
            .wait_while(done, |done| done.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        match done.clone()?.ok()? {
            Compiled::Stored => read(&self.path),
            Compiled::Memory(bytes) => Some(bytes.to_vec()),
        }
    }
}

/// An object file ends in the hash of what comes before.
fn read(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = std::fs::read(path).ok()?;
    let length = bytes.len().checked_sub(32)?;
    let intact = blake3::hash(&bytes[..length]).as_bytes() == &bytes[length..];
    bytes.truncate(length);
    intact.then_some(bytes)
}

/// Removes the unused objects of a store that no program has open. The lock
/// keeps programs from opening it meanwhile.
fn prune_closed(directory: &Path) {
    let mut stores = open_stores();
    match stores.as_mut().and_then(|open| open.get_mut(directory)) {
        // The last of the programs that opened it since then does it.
        Some(open) => open.changed = true,
        None => prune(directory),
    }
}

/// Removes the objects that no program lists.
fn prune(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let (mut lists, mut objects) = (Vec::new(), Vec::new());
    for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("units") => lists.push(path),
            Some("o") => objects.push(path),
            _ => {}
        }
    }
    let mut used = HashSet::new();
    for list in lists {
        let Ok(bytes) = std::fs::read(list) else {
            return;
        };
        used.extend(bytes.as_chunks::<32>().0.iter().copied());
    }
    for object in objects {
        let name = object.file_stem().and_then(|stem| stem.to_str());
        let key = name.and_then(|name| blake3::Hash::from_hex(name).ok());
        if key.is_none_or(|key| !used.contains(key.as_bytes())) {
            let _ = std::fs::remove_file(object);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects(directory: &Path) -> usize {
        std::fs::read_dir(directory.join(".backend-units"))
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path().extension() == Some("o".as_ref()))
            .count()
    }

    fn compile(store: &Store, key: Key, object: &[u8]) {
        match store.claim(key) {
            Claim::Compile(pending) => pending.finish(object),
            Claim::Wait(_) => panic!("nobody else compiles the unit"),
        }
    }

    #[test]
    fn programs_share_objects_until_no_list_names_them() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-store"));
        let directory = scratch.path();
        let first = Store::open(&directory.join("first")).unwrap();
        compile(&first, [1; 32], b"one");
        compile(&first, [2; 32], b"two");
        first.keep(&[[1; 32], [2; 32]]);
        drop(first);

        let second = Store::open(&directory.join("second")).unwrap();
        assert_eq!(second.read(&[2; 32]).unwrap(), b"two");
        assert!(second.read(&[3; 32]).is_none());
        compile(&second, [3; 32], b"three");
        second.keep(&[[2; 32], [3; 32]]);
        drop(second);
        assert_eq!(objects(directory), 3);

        // An edit of the first program leaves what the second one uses.
        let first = Store::open(&directory.join("first")).unwrap();
        compile(&first, [4; 32], b"four");
        first.keep(&[[4; 32]]);
        assert_eq!(objects(directory), 4, "another program may be open");
        drop(first);
        super::super::finish_caches();
        assert_eq!(objects(directory), 3);
        let first = Store::open(&directory.join("first")).unwrap();
        assert!(first.read(&[1; 32]).is_none());
        assert_eq!(first.read(&[2; 32]).unwrap(), b"two");

        // While a program has the store open, nothing is removed.
        first.keep(&[[2; 32]]);
        compile(&first, [5; 32], b"five");
        prune_closed(directory.join(".backend-units").as_path());
        assert!(first.read(&[5; 32]).is_some());
        drop(first);
        super::super::finish_caches();
        assert_eq!(objects(directory), 2);
    }

    #[test]
    fn a_damaged_object_is_not_used() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-damage"));
        let store = Store::open(&scratch.path().join("program")).unwrap();
        compile(&store, [1; 32], b"object");
        let path = store.path(&[1; 32]);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(store.read(&[1; 32]).is_none());
        std::fs::write(&path, &bytes[..7]).unwrap();
        assert!(store.read(&[1; 32]).is_none());
    }

    #[test]
    fn a_program_waits_for_the_unit_that_another_one_compiles() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-claims"));
        let first = Store::open(&scratch.path().join("first")).unwrap();
        let second = Store::open(&scratch.path().join("second")).unwrap();
        let Claim::Compile(pending) = first.claim([1; 32]) else {
            panic!("the first claim compiles");
        };
        let Claim::Compile(abandoned) = first.claim([2; 32]) else {
            panic!("the first claim compiles");
        };
        let (Claim::Wait(waiting), Claim::Wait(hopeless)) =
            (second.claim([1; 32]), second.claim([2; 32]))
        else {
            panic!("the second claim waits");
        };
        std::thread::scope(|scope| {
            let object = scope.spawn(|| waiting.object());
            pending.finish(b"object");
            assert_eq!(object.join().unwrap().unwrap(), b"object");
        });
        // A program that fails keeps nobody waiting.
        drop(abandoned);
        assert!(hopeless.object().is_none());
    }
}
