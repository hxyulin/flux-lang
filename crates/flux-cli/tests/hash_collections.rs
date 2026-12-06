//! Collision, ownership and borrowing oracles for custom-hasher collections.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::hash;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;
extern crate alloc as alloc_crate;
#[path = "../../../library/std/src/collections/hash_map.rs"]
#[allow(unused_imports, reason = "std reexports the test does not use")]
mod hash_map;

#[test]
fn panicking_drops_preserve_collection_counts() {
    use hash_map::DefaultHasher;
    use std::cell::Cell;
    use std::hash::BuildHasherDefault;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    struct Owner<'a>(&'a Cell<bool>);
    impl Drop for Owner<'_> {
        fn drop(&mut self) {
            if self.0.replace(false) {
                panic!("drop once");
            }
        }
    }
    let panic = Cell::new(false);
    for clear in [false, true] {
        let mut map =
            hash_map::HashMap::<usize, Owner<'_>, BuildHasherDefault<DefaultHasher>>::default();
        for key in 0..20 {
            map.insert(key, Owner(&panic));
        }
        panic.set(true);
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                if clear {
                    map.clear();
                } else {
                    map.retain(|_, _| false);
                }
            }))
            .is_err()
        );
        // `clear` leaks the entries after the one that panics, as std does.
        let left = if clear { 0 } else { 19 };
        assert_eq!(map.len(), left);
        assert_eq!(map.iter().count(), map.len());
        assert_eq!(map.iter().len(), map.len());
        for key in 20..40 {
            map.insert(key, Owner(&panic));
        }
        assert_eq!(map.len(), left + 20);
        map.clear();
        assert!(map.is_empty());
        map.insert(99, Owner(&panic));
        assert_eq!(map.replace_key(99, Owner(&panic)), Some(99));
        assert!(map.contains_key(&99));
        let mut drain = map.drain();
        assert_eq!(
            drain.remaining_entries().next().map(|(&key, _)| key),
            Some(99)
        );
        drop(drain.next());
        assert!(drain.remaining_entries().next().is_none());
    }
}

#[test]
fn panicking_hashers_and_clones_keep_tables_consistent() {
    use std::cell::Cell;
    use std::hash::{BuildHasherDefault, Hasher};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    thread_local! {
        static HASHES_LEFT: Cell<usize> = const { Cell::new(usize::MAX) };
        static LIVE: Cell<isize> = const { Cell::new(0) };
    }
    /// Every key collides, so removals leave DELETED slots behind; hashing
    /// panics once `HASHES_LEFT` runs out.
    #[derive(Default)]
    struct Flat;
    impl Hasher for Flat {
        fn write(&mut self, _: &[u8]) {}
        fn finish(&self) -> u64 {
            let left = HASHES_LEFT.get();
            assert!(left != 0, "hash");
            HASHES_LEFT.set(left - 1);
            0x0123_4567_89ab_cdef
        }
    }
    struct Counted(u64);
    impl Counted {
        fn new(value: u64) -> Self {
            LIVE.set(LIVE.get() + 1);
            Self(value)
        }
    }
    impl Clone for Counted {
        fn clone(&self) -> Self {
            assert!(self.0 != 7, "clone");
            Self::new(self.0)
        }
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            LIVE.set(LIVE.get() - 1);
        }
    }
    type Map = hash_map::HashMap<u64, Counted, BuildHasherDefault<Flat>>;
    let consistent = |map: &Map| {
        assert_eq!(map.iter().count(), map.len());
        assert!(map.keys().all(|key| map.contains_key(key)));
        assert_eq!(LIVE.get(), map.len() as isize);
    };

    for fail in [false, true] {
        // Refilling a table of DELETED slots rehashes it in place; entries
        // a failing hasher leaves unplaced are dropped.
        let mut map = Map::with_capacity_and_hasher(100, Default::default());
        let capacity = map.capacity() as u64;
        for key in 0..capacity {
            map.insert(key, Counted::new(key));
        }
        for key in 10..capacity {
            map.remove(&key);
        }
        // The first insert hashes its key and then the ten entries left.
        HASHES_LEFT.set(if fail { 5 } else { usize::MAX });
        let result = catch_unwind(AssertUnwindSafe(|| {
            for key in 1000..1000 + capacity / 2 {
                map.insert(key, Counted::new(key));
            }
        }));
        HASHES_LEFT.set(usize::MAX);
        assert_eq!(result.is_err(), fail);
        assert!(map.capacity() as u64 <= capacity);
        consistent(&map);
        for key in 5000..5100 {
            map.insert(key, Counted::new(key));
        }
        consistent(&map);
        drop(map);
        assert_eq!(LIVE.get(), 0);
    }

    // A failing hasher while growing leaves the table as it was.
    let mut map = Map::default();
    for key in 1..8 {
        map.insert(key, Counted::new(key));
    }
    HASHES_LEFT.set(3);
    assert!(catch_unwind(AssertUnwindSafe(|| map.reserve(100))).is_err());
    HASHES_LEFT.set(usize::MAX);
    assert_eq!(map.len(), 7);
    consistent(&map);

    // A failing clone drops the clones made so far.
    assert!(catch_unwind(AssertUnwindSafe(|| map.clone())).is_err());
    consistent(&map);
    map.remove(&7);
    let copy = map.clone();
    assert_eq!(copy.capacity(), map.capacity());
    drop(copy);
    consistent(&map);
    drop(map);
    assert_eq!(LIVE.get(), 0);
}

fn bounded(command: &mut Command, root: &Path, label: &str) -> Output {
    support::process::run(command, root, label, Duration::from_secs(30)).completed()
}

#[test]
fn custom_hasher_collections_match_rustc() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = repo.join(format!("out/hash-collections/{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let source = repo.join("tests/run/hash_collections.rs");
    let reference = root.join("reference");
    let built = bounded(
        Command::new("rustc")
            .args([
                "--edition=2024",
                "-C",
                "panic=abort",
                "-C",
                "overflow-checks=off",
            ])
            .arg(&source)
            .arg("-o")
            .arg(&reference),
        &root,
        "rustc-build",
    );
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let expected = bounded(&mut Command::new(&reference), &root, "rustc-run");
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    for optimized in [false, true] {
        let executable = root.join(format!("flux-{optimized}"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_fluxc"));
        command.arg("build").arg(&source).arg("-o").arg(&executable);
        if optimized {
            command.arg("-O");
        }
        let built = bounded(&mut command, &root, &format!("build-{optimized}"));
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let actual = bounded(
            &mut Command::new(&executable),
            &root,
            &format!("run-{optimized}"),
        );
        assert_eq!(actual.status.code(), expected.status.code());
        assert_eq!(actual.stdout, expected.stdout);
        assert_eq!(actual.stderr, expected.stderr);
    }
}
