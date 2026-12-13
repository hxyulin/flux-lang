//! One process's proofs that cached build-script output is still fresh.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use super::{Digest, Stamp, environment, field, inherited_environment, optional_value};

const MAX_SCRIPTS: usize = 64;
const MAX_PATHS: usize = 2 * 1024;

#[derive(Default)]
pub(super) struct Paths {
    stamps: BTreeMap<PathBuf, Stamp>,
    resolved: BTreeMap<PathBuf, PathBuf>,
}

impl Paths {
    pub(super) fn record(&mut self, path: &Path, stamp: Stamp) -> bool {
        if !stamp.settled() || self.stamps.len() >= MAX_PATHS {
            return false;
        }
        let prior = self.stamps.insert(path.to_owned(), stamp);
        prior.is_none_or(|old| old == stamp)
    }

    pub(super) fn resolved(&mut self, path: &Path, resolved: &Path) -> bool {
        let prior = self.resolved.insert(path.to_owned(), resolved.to_owned());
        prior.is_none_or(|old| old == resolved)
    }

    // Scripts can watch many files in one directory. For direct siblings,
    // canonicalize the directory once per probe. Its settled stamp guards
    // the entry names (including case), and every leaf keeps its own stamp.
    fn share_parents(&mut self) {
        let mut groups = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
        for (path, resolved) in &self.resolved {
            if path.as_os_str() == resolved.as_os_str()
                && self.stamps.contains_key(path)
                && let Some(parent) = path.parent()
            {
                groups
                    .entry(parent.to_owned())
                    .or_default()
                    .push(path.clone());
            }
        }
        for (parent, children) in groups {
            if children.len() < 2 || self.stamps.len() >= MAX_PATHS {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(&parent) else {
                continue;
            };
            let stamp = Stamp::of(&metadata);
            if !metadata.is_dir()
                || !stamp.settled()
                || self.stamps.get(&parent).is_some_and(|old| *old != stamp)
                || self.resolved.get(&parent).is_some_and(|old| *old != parent)
                || !children.iter().all(|path| {
                    path.canonicalize()
                        .is_ok_and(|current| current.as_os_str() == path.as_os_str())
                })
            {
                continue;
            }
            for child in children {
                self.resolved.remove(&child);
            }
            self.stamps.insert(parent.clone(), stamp);
            self.resolved.insert(parent.clone(), parent);
        }
    }

    fn is_current(&self) -> bool {
        self.resolved.iter().all(|(path, resolved)| {
            path.canonicalize()
                .is_ok_and(|current| current == *resolved)
        }) && self.stamps.iter().all(|(path, stamp)| {
            fs::symlink_metadata(path).is_ok_and(|current| Stamp::of(&current) == *stamp)
        })
    }
}

struct Script {
    invocation: Digest,
    inherited: Option<Digest>,
    environment: BTreeMap<String, Digest>,
    paths: Paths,
    stdout: Arc<str>,
}

static SCRIPTS: Mutex<BTreeMap<PathBuf, Arc<Script>>> = Mutex::new(BTreeMap::new());

pub(super) fn enabled() -> bool {
    crate::daemon::serving() && std::env::var_os("FLUX_EXPERIMENT_HOST_FRESHNESS").is_some()
}

pub(super) fn reuse(record: &Path, out: &Path, command: &Command) -> Option<Arc<str>> {
    let previous = SCRIPTS
        .lock()
        .expect("script proof cache poisoned")
        .get(record)?
        .clone();
    (previous.invocation == invocation(out, command)?
        && previous
            .inherited
            .is_none_or(|hash| hash == inherited_environment(command))
        && previous
            .environment
            .iter()
            .all(|(name, &hash)| environment(command, name) == hash)
        && previous.paths.is_current())
    .then(|| previous.stdout.clone())
}

pub(super) fn save(
    record: PathBuf,
    out: &Path,
    command: &Command,
    mut proof: Paths,
    uses_inherited: bool,
    environment: BTreeMap<String, Digest>,
    stdout: Arc<str>,
) {
    let Some(invocation) = invocation(out, command) else {
        return;
    };
    proof.share_parents();
    let script = Arc::new(Script {
        invocation,
        inherited: uses_inherited.then(|| inherited_environment(command)),
        environment,
        paths: proof,
        stdout,
    });
    let mut scripts = SCRIPTS.lock().expect("script proof cache poisoned");
    if scripts.len() >= MAX_SCRIPTS && !scripts.contains_key(&record) {
        scripts.clear();
    }
    scripts.insert(record, script);
}

fn invocation(out: &Path, command: &Command) -> Option<Digest> {
    let mut hash = blake3::Hasher::new();
    field(&mut hash, out.as_os_str());
    field(&mut hash, command.get_program());
    field(&mut hash, command.get_current_dir()?.as_os_str());
    for (name, value) in command.get_envs() {
        field(&mut hash, name);
        optional_value(&mut hash, value);
    }
    Some(hash.finalize().into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn sibling_proof_keeps_leaf_stamps_and_aliases() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-siblings"));
        let root = scratch.path().canonicalize().unwrap();
        let directory = root.join("watched");
        fs::create_dir(&directory).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&directory, &alias).unwrap();
        let first = directory.join("first");
        let second = directory.join("second");
        let third = directory.join("third");
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        fs::write(&third, "third").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2100));

        let mut paths = Paths::default();
        for path in [
            &first,
            &second,
            &third,
            &alias.join("first"),
            &alias.join("second"),
        ] {
            assert!(paths.record(path, Stamp::settled_file(path).unwrap()));
            assert!(paths.resolved(path, &path.canonicalize().unwrap()));
        }
        paths.share_parents();
        assert_eq!(paths.resolved.len(), 3);
        assert_eq!(paths.resolved[&directory], directory);
        assert_eq!(paths.resolved[&alias.join("first")], first);
        assert_eq!(paths.resolved[&alias.join("second")], second);
        assert!(paths.is_current());

        fs::write(&third, "changed").unwrap();
        assert!(!paths.is_current());
    }

    #[test]
    fn proof_checks_command_and_new_directory_entries() {
        let scratch = crate::scratch::Scratch::new(std::env::temp_dir().join("flux-script-proof"));
        let root = scratch.path();
        let directory = root.join("watched");
        fs::create_dir(&directory).unwrap();
        let record = root.join("script-fresh.json");
        fs::write(&record, "record").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2100));
        let mut paths = Paths::default();
        assert!(paths.record(&record, Stamp::settled_file(&record).unwrap()));
        assert!(paths.record(
            &directory,
            Stamp::of(&fs::symlink_metadata(&directory).unwrap())
        ));
        let mut command = Command::new(root.join("script"));
        command.current_dir(root).env("MODE", "first");
        save(
            record.clone(),
            root,
            &command,
            paths,
            false,
            BTreeMap::new(),
            "output".into(),
        );
        assert_eq!(reuse(&record, root, &command).as_deref(), Some("output"));
        command.env("MODE", "second");
        assert!(reuse(&record, root, &command).is_none());
        command.env("MODE", "first");
        fs::write(directory.join("new"), "new input").unwrap();
        assert!(reuse(&record, root, &command).is_none());
    }
}
