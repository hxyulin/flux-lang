//! Reads and parses module files before the collector asks for them.
//!
//! The collector finds the modules of a crate one by one, while it expands
//! macros. The declarations themselves are visible in the tokens of a file
//! much earlier. Readers on idle slots of the crate graph follow them, at
//! first while the driver still loads the crate's dependencies. A file that
//! configuration leaves out is read for nothing, and a file that only a macro
//! names is left to the collector.

use crate::source::{ParsedSource, SourceFile, SourceParseCache};
use crate::workers;
use flux_syntax::{Edition, SyntaxKind};
use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The collector expands macros between two files, so a few readers stay
/// ahead of it.
const MOST_READERS: usize = 4;

/// The readers of one compilation. They stop when this drops.
#[derive(Debug)]
pub struct ReadAhead {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    cache: Option<&'static SourceParseCache>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    files: Vec<File>,
    by_path: FxHashMap<PathBuf, usize>,
    /// The files to read. The last is the first that the collector needs.
    queue: Vec<usize>,
    readers: usize,
    closed: bool,
}

#[derive(Debug)]
struct File {
    edition: Edition,
    /// Where the module can be.
    paths: Vec<PathBuf>,
    root: bool,
    progress: Progress,
}

#[derive(Debug)]
enum Progress {
    Queued,
    Reading,
    /// What a reader found, with the modules that the file declares.
    Read(Option<(ParsedSource, Vec<Vec<PathBuf>>)>),
    Taken,
}

impl ReadAhead {
    /// Starts to read `roots` and the modules that they declare, if the crate
    /// graph has more slots than the caller's.
    pub fn start(
        roots: impl IntoIterator<Item = (PathBuf, Edition)>,
        cache: Option<&'static SourceParseCache>,
    ) -> Option<Self> {
        if workers::pool_capacity() < 2 {
            return None;
        }
        let shared = Arc::new(Shared {
            cache,
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let mut state = shared.state();
        for (path, edition) in roots {
            state.declare(vec![vec![path]], edition, true);
        }
        shared.start_readers(state);
        Some(Self { shared })
    }

    /// The file at `path`, if a reader has begun it. A file that still waits
    /// for a reader belongs to the caller from now on.
    pub(crate) fn take(&self, path: &Path, edition: Edition) -> Option<ParsedSource> {
        let mut state = self.shared.state();
        let index = *state.by_path.get(path)?;
        while matches!(state.files[index].progress, Progress::Reading) {
            state = self.shared.wait(state);
        }
        let progress = std::mem::replace(&mut state.files[index].progress, Progress::Taken);
        let Progress::Read(Some((source, modules))) = progress else {
            return None;
        };
        if source.file.path != path || source.file.edition != edition {
            return None;
        }
        if !state.files[index].root {
            state.declare(modules, edition, false);
            self.shared.start_readers(state);
        }
        Some(source)
    }

    /// Reads the modules of a file that the caller read itself.
    pub(crate) fn follow(&self, file: &SourceFile) {
        let mut state = self.shared.state();
        let root = (state.by_path.get(&file.path)).is_some_and(|&index| state.files[index].root);
        state.declare(declared_modules(file, root), file.edition, false);
        self.shared.start_readers(state);
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.changed.notify_all();
    }
}

impl State {
    /// Queues modules in front of those that were declared before.
    fn declare(&mut self, modules: Vec<Vec<PathBuf>>, edition: Edition, root: bool) {
        for paths in modules.into_iter().rev() {
            if paths.iter().any(|path| self.by_path.contains_key(path)) {
                continue;
            }
            let index = self.files.len();
            for path in &paths {
                self.by_path.insert(path.clone(), index);
            }
            self.files.push(File {
                edition,
                paths,
                root,
                progress: Progress::Queued,
            });
            self.queue.push(index);
        }
    }

    /// Removes the files that the collector took from the front of the queue.
    fn has_work(&mut self) -> bool {
        while let Some(&index) = self.queue.last() {
            if matches!(self.files[index].progress, Progress::Queued) {
                return true;
            }
            self.queue.pop();
        }
        false
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the readers for new files, and starts more for a long queue.
    fn start_readers(self: &Arc<Self>, mut state: MutexGuard<'_, State>) {
        let wanted = state.queue.len().div_ceil(2).min(MOST_READERS);
        while state.readers < wanted {
            let shared = self.clone();
            let reader = std::thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn(move || shared.read_files());
            // The collector can read every file itself.
            if reader.is_err() {
                break;
            }
            state.readers += 1;
        }
        drop(state);
        self.changed.notify_all();
    }

    fn read_files(self: Arc<Self>) {
        loop {
            let mut state = self.state();
            while !state.closed && !state.has_work() {
                state = self.wait(state);
            }
            if state.closed {
                return;
            }
            drop(state);
            let Some(_slot) = workers::borrow(Duration::from_millis(20)) else {
                if workers::pool_capacity() == 0 {
                    return;
                }
                continue;
            };
            while let Some(index) = self.next() {
                self.read(index);
            }
        }
    }

    fn next(&self) -> Option<usize> {
        let mut state = self.state();
        if state.closed || !state.has_work() {
            return None;
        }
        let index = state.queue.pop()?;
        state.files[index].progress = Progress::Reading;
        Some(index)
    }

    fn read(self: &Arc<Self>, index: usize) {
        /// The collector waits for a file that a reader has begun, so the
        /// file must get a result even if the reader panics.
        struct Finish<'a> {
            shared: &'a Arc<Shared>,
            index: usize,
            found: Option<(ParsedSource, Vec<Vec<PathBuf>>)>,
        }
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                let mut state = self.shared.state();
                let file = &mut state.files[self.index];
                let edition = file.edition;
                let modules = match &mut self.found {
                    // The collector reads each root, so its modules can start.
                    Some((_, modules)) if file.root => std::mem::take(modules),
                    _ => Vec::new(),
                };
                file.progress = Progress::Read(self.found.take());
                state.declare(modules, edition, false);
                self.shared.start_readers(state);
            }
        }
        let (edition, paths, root) = {
            let state = self.state();
            let file = &state.files[index];
            (file.edition, file.paths.clone(), file.root)
        };
        let mut finish = Finish {
            shared: self,
            index,
            found: None,
        };
        // The collector reports a file that cannot be read.
        finish.found = (paths.iter())
            .find_map(|path| SourceFile::read(path, edition, self.cache).ok())
            .map(|source| {
                let modules = declared_modules(&source.file, root);
                (source, modules)
            });
    }
}

/// The files of the modules that `file` declares, also inside of macro calls.
/// Every module has the two places where its file can be.
fn declared_modules(file: &SourceFile, root: bool) -> Vec<Vec<PathBuf>> {
    let parent = file.path.parent().unwrap_or_else(|| Path::new(""));
    let mut directories = vec![(
        if root || file.path.ends_with("mod.rs") {
            parent.to_path_buf()
        } else {
            file.path.with_extension("")
        },
        0,
    )];
    let tokens: Vec<_> = (file.parse.root().tokens())
        .filter(|token| !token.kind().is_trivia())
        .collect();
    let mut modules = Vec::new();
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        match token.kind() {
            SyntaxKind::L_CURLY => depth += 1,
            SyntaxKind::R_CURLY => {
                depth = depth.saturating_sub(1);
                if directories.len() > 1 && directories.last().is_some_and(|last| last.1 > depth) {
                    directories.pop();
                }
            }
            SyntaxKind::MOD_KW => {
                let [name, end, ..] = &tokens[index + 1..] else {
                    break;
                };
                if name.kind() != SyntaxKind::IDENT {
                    continue;
                }
                let name = name.text();
                let (directory, _) = directories.last().expect("the directory of the file");
                let nested = directory.join(name);
                match end.kind() {
                    SyntaxKind::SEMICOLON if !is_test(&tokens[..index]) => modules.push(vec![
                        directory.join(format!("{name}.rs")),
                        nested.join("mod.rs"),
                    ]),
                    SyntaxKind::L_CURLY => directories.push((nested, depth + 1)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    modules
}

/// Whether the tokens before a module end in `#[cfg(test)]`. Tests compile
/// without readers of their modules, and other builds never read those.
fn is_test(before: &[flux_syntax::SyntaxToken<'_>]) -> bool {
    const TEST: [&str; 7] = ["#", "[", "cfg", "(", "test", ")", "]"];
    (before.len() >= TEST.len())
        && before[before.len() - TEST.len()..]
            .iter()
            .map(|token| token.text())
            .eq(TEST)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceCrate, SourceDb};

    /// A crate on disk, deleted at the end of its test.
    struct Crate(PathBuf);

    impl Crate {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let directory =
                std::env::temp_dir().join(format!("flux-read-ahead-{name}-{}", std::process::id()));
            for (path, text) in files {
                let path = directory.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Self(directory)
        }

        fn root(&self) -> PathBuf {
            self.0.join("lib.rs")
        }

        /// The paths and texts in the order of their IDs, and the messages.
        fn collect(&self, ahead: Option<ReadAhead>) -> (Vec<(PathBuf, String)>, Vec<String>) {
            let mut db = SourceDb::new();
            let before = db.all_files().len();
            db.read_ahead(ahead);
            let root = db.load_with_edition(&self.root(), Edition::E2024).unwrap();
            let collected = crate::collect_sources(
                &mut db,
                &[SourceCrate {
                    root,
                    name: flux_intern::Symbol::intern("sample"),
                    dependencies: Vec::new(),
                }],
            );
            let files = (db.all_files()[before..].iter())
                .map(|file| (file.path.clone(), file.text().to_owned()))
                .collect();
            let messages = (collected.items.diagnostics.iter())
                .map(|diagnostic| diagnostic.message.to_string())
                .collect();
            (files, messages)
        }
    }

    impl Drop for Crate {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Waits until readers have finished `count` files.
    fn wait_for(ahead: &ReadAhead, count: usize) {
        loop {
            let state = ahead.shared.state();
            let read = (state.files.iter())
                .filter(|file| matches!(file.progress, Progress::Read(_)))
                .count();
            if read >= count {
                return;
            }
            drop(ahead.shared.wait(state));
        }
    }

    /// Opens a pool for the test. It closes before another test can open one.
    fn graph() -> (impl Drop, std::sync::MutexGuard<'static, ()>) {
        let guard = (workers::GRAPH.lock()).unwrap_or_else(PoisonError::into_inner);
        (workers::open_pool(4), guard)
    }

    #[test]
    fn files_read_ahead_give_the_same_crate() {
        let sample = Crate::new(
            "same",
            &[
                (
                    "lib.rs",
                    "mod a; mod b { mod c; } #[path = \"other.rs\"] mod d; mod gone; #[cfg(any())] mod off; fn f() {}",
                ),
                ("a.rs", "\u{feff}mod deep; pub fn a() {}"),
                (
                    "a/deep.rs",
                    "macro_rules! m { ($n:ident) => { mod $n; } } m!(named); mod e;",
                ),
                ("a/deep/named.rs", "pub fn named() {}"),
                ("a/deep/e/mod.rs", "pub fn e() {}"),
                ("b/c.rs", "pub fn c() {}"),
                ("other.rs", "pub fn d() {}"),
                ("off.rs", "this does not parse ("),
            ],
        );
        let alone = sample.collect(None);
        // Seven sources and the expansion of `m!`.
        assert_eq!(alone.0.len(), 8);
        assert!(
            alone.1.iter().any(|message| message.contains("`gone`")),
            "{:?}",
            alone.1
        );
        let _graph = graph();
        let start = || ReadAhead::start([(sample.root(), Edition::E2024)], None).unwrap();
        assert_eq!(sample.collect(Some(start())), alone);
        // The root, `a`, `c`, `d`, `gone` and `off` are in sight at once.
        let ahead = start();
        wait_for(&ahead, 6);
        assert_eq!(sample.collect(Some(ahead)), alone);
    }

    #[test]
    fn the_caller_reads_what_no_reader_has_begun() {
        let sample = Crate::new("busy", &[("lib.rs", "mod a;"), ("a.rs", "fn a() {}")]);
        let _graph = graph();
        workers::reserve(4);
        let ahead = ReadAhead::start([(sample.root(), Edition::E2024)], None).unwrap();
        assert!(ahead.take(&sample.root(), Edition::E2024).is_none());
        let source = SourceFile::read(&sample.root(), Edition::E2024, None).unwrap();
        ahead.follow(&source.file);
        workers::unreserve(4);
        wait_for(&ahead, 1);
        let found = ahead.take(&sample.0.join("a.rs"), Edition::E2024).unwrap();
        assert_eq!(found.file.text(), "fn a() {}");
        assert!(ahead.take(&sample.0.join("a.rs"), Edition::E2024).is_none());
    }

    #[test]
    fn a_crate_outside_a_graph_has_no_readers() {
        let _guard = (workers::GRAPH.lock()).unwrap_or_else(PoisonError::into_inner);
        assert!(ReadAhead::start([(PathBuf::from("lib.rs"), Edition::E2024)], None).is_none());
    }

    fn modules(path: &str, text: &str, root: bool) -> Vec<Vec<PathBuf>> {
        let mut db = SourceDb::empty();
        let file = db.add(path, text);
        declared_modules(db.file(file), root)
    }

    #[test]
    fn declarations_name_both_places_of_a_module() {
        let found = modules(
            "src/lib.rs",
            "mod a; pub mod inner { pub(crate) mod b; } macro! { mod c; }\
             #[cfg(test)] mod tests; fn mod_like() {} mod d;",
            true,
        );
        let expected: Vec<Vec<PathBuf>> = [
            ["src/a.rs", "src/a/mod.rs"],
            ["src/inner/b.rs", "src/inner/b/mod.rs"],
            ["src/c.rs", "src/c/mod.rs"],
            ["src/d.rs", "src/d/mod.rs"],
        ]
        .map(|paths| paths.map(PathBuf::from).to_vec())
        .to_vec();
        assert_eq!(found, expected);
        let nested = |path, root| modules(path, "mod x;", root)[0][0].clone();
        assert_eq!(nested("src/a.rs", false), Path::new("src/a/x.rs"));
        assert_eq!(nested("src/a/mod.rs", false), Path::new("src/a/x.rs"));
        assert_eq!(nested("src/bin/tool.rs", true), Path::new("src/bin/x.rs"));
    }
}
