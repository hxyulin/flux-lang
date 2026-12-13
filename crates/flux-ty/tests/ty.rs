//! Snapshot tests for type inference.
//!
//! Every `tests/data/ok/*.rs` must type-check without diagnostics (and
//! compile with rustc), and every `err/*.rs` must report at least one;
//! each has a `.ty` file next to it with every function's signature and
//! binding types, then the diagnostics. Run with `UPDATE_EXPECT=1` to
//! write missing or changed snapshots, then review the diff.

#[path = "../../flux-syntax/tests/support/corpus.rs"]
mod corpus;

#[path = "../../../tests/support/cases.rs"]
#[allow(dead_code, reason = "fixture binaries use only case selection")]
mod cases;

use std::fs;
use std::path::{Path, PathBuf};

use corpus::Budget;

fn fixtures(dir: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(dir);
    let mut dirs = vec![dir.clone()];
    // Architecture APIs are absent on other hosts. Keep their snapshots in
    // a matching directory instead of weakening their expected diagnostics.
    let arch = dir.join(std::env::consts::ARCH);
    if arch.is_dir() {
        dirs.push(arch);
    }
    let mut files: Vec<_> = dirs
        .into_iter()
        .flat_map(|dir| {
            fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    files
        .into_iter()
        .filter(|path| cases::path_selected(path))
        .collect()
}

fn check_dir(name: &str, expect_errors: bool) {
    let update = std::env::var_os("UPDATE_EXPECT").is_some();
    let mut failures = Vec::new();
    for path in fixtures(name) {
        let text = fs::read_to_string(&path).unwrap();
        let (db, root, hir) = flux_hir::lower_text(&path, &text);
        let parse = &db.file(root).parse;
        assert!(
            parse.errors().is_empty() && hir.diagnostics.is_empty(),
            "{} must parse and lower cleanly:\n{:#?}\n{:#?}",
            path.display(),
            parse.errors(),
            hir.diagnostics
        );
        let typed = flux_ty::check_file(&hir);
        let actual = typed.debug_dump(&hir);
        if typed.diagnostics.is_empty() == expect_errors {
            failures.push(format!(
                "{}: expected {}diagnostics\n{actual}",
                path.display(),
                if expect_errors { "" } else { "no " },
            ));
        }
        let snapshot = path.with_extension("ty");
        match fs::read_to_string(&snapshot) {
            Ok(expected) if expected == actual => {}
            _ if update => fs::write(&snapshot, &actual).unwrap(),
            Ok(_) => failures.push(format!(
                "{} differs from {} (rerun with UPDATE_EXPECT=1 to update)",
                path.display(),
                snapshot.display()
            )),
            Err(_) => failures.push(format!(
                "{} is missing (rerun with UPDATE_EXPECT=1 to create it)",
                snapshot.display()
            )),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn ok_fixtures() {
    check_dir("ok", false);
}

#[test]
fn err_fixtures() {
    check_dir("err", true);
}

/// `core`'s signatures are resolved once per process and a program's
/// after them; that gives what resolving everything again does.
#[test]
fn shared_core_signatures() {
    for path in fixtures("ok").into_iter().chain(fixtures("err")) {
        let text = fs::read_to_string(&path).unwrap();
        let (_, _, hir) = flux_hir::lower_text(&path, &text);
        let (mut shared, mut shared_diagnostics) = flux_ty::signatures(&hir.items);
        let (mut all, mut all_diagnostics) = flux_ty::signatures_checked(&hir.items, true, None);
        let name = path.display();
        for (module, _) in hir.items.modules.iter() {
            assert_eq!(
                shared.traits_in_scope.get(module),
                all.traits_in_scope.get(module),
                "{name}: traits_in_scope mismatch for {module:?}"
            );
        }
        shared.impl_index = Default::default();
        all.impl_index = Default::default();
        shared.traits_in_scope = Default::default();
        all.traits_in_scope = Default::default();
        assert_eq!(format!("{shared:?}"), format!("{all:?}"), "{name}");
        flux_hir::Diagnostic::sort(&mut shared_diagnostics);
        flux_hir::Diagnostic::sort(&mut all_diagnostics);
        assert_eq!(shared_diagnostics, all_diagnostics, "{name}");
    }
}

fn main_error(text: &str) -> Option<String> {
    let (_, _, hir) = flux_hir::lower_text("main.rs", text);
    let (sigs, _) = flux_ty::signatures(&hir.items);
    flux_ty::check_main(&hir.items, &sigs).map(|d| d.message)
}

#[test]
fn main_function() {
    assert_eq!(main_error("fn main() {}"), None);
    assert_eq!(main_error("fn main() -> ! { loop {} }"), None);
    assert_eq!(
        main_error("fn f() {}").as_deref(),
        Some("`main` function not found in crate `main`")
    );
    assert_eq!(
        main_error("fn main(x: i32) {}").as_deref(),
        Some("`main` function cannot take parameters")
    );
    assert_eq!(
        main_error("fn main() -> i32 { 0 }").as_deref(),
        Some("`main` has invalid return type `i32`")
    );
    assert_eq!(
        main_error("unsafe fn main() {}").as_deref(),
        Some("`main` function is not allowed to be `unsafe`")
    );
}

/// `Self { .. }` of a struct whose type is in error (its lifetime
/// parameter is unsupported) has no field types to check against.
#[test]
fn record_of_struct_in_error() {
    let text = "struct S<'a> { x: &'a i32, n: i32 }\n\
                impl<'a> S<'a> { fn new(x: &'a i32) -> Self { Self { x, n: 1 } } }\n\
                fn main() {}\n";
    let (_, _, hir) = flux_hir::lower_text_bare("main.rs", text);
    flux_ty::check_file(&hir);
}

/// A binding bound by reference in one alternative and by value in
/// another (E0409, from lowering) has a different type in each, which
/// rustc reports too, at the later one.
#[test]
fn or_pattern_binding_modes() {
    let text = "fn f(x: (i32, i32)) -> i32 { match x { (ref a, 0) | (a, _) => *a } }\n\
                fn g(x: (i32, i32)) -> i32 { match x { (mut a, 0) | (a, _) => a } }\n\
                fn main() {}\n";
    let (_, _, hir) = flux_hir::lower_text_bare("main.rs", text);
    let typed = flux_ty::check_file(&hir);
    let found: Vec<(u32, &str)> = typed
        .diagnostics
        .iter()
        .map(|d| (d.range.start(), d.message.as_str()))
        .collect();
    assert_eq!(
        found,
        [(53, "mismatched types: expected `&i32`, found `i32`")],
        "only by-reference and by-value bindings differ in type"
    );
}

/// Errors are reported once, where they are, as rustc does not report
/// errors involving error types: what matches a value of an error type, a receiver whose type is not
/// known after errors, and what a failed import names.
#[test]
fn errors_do_not_cascade() {
    let text = "use core::cmp::NoSuchThing;\n\
                struct Holder { missing: Unknown }\n\
                fn slice_bindings(v: &[u8]) -> u8 {\n\
                    match v { [first, rest @ ..] => first.wrapping_add(rest.len() as u8), _ => 0 }\n\
                }\n\
                fn through_error(s: &str) -> usize {\n\
                    match s.no_such_method() { Some(rest) => rest.trim().len() + rest.other(), None => 0 }\n\
                }\n\
                fn unknown_field(h: &Holder) -> usize {\n\
                    let mut n = 0;\n\
                    for x in &h.missing { n += x.size(); }\n\
                    n\n\
                }\n\
                fn imported(r: NoSuchThing) -> u8 { let NoSuchThing(x) = r; x }\n\
                fn main() {}\n";
    let (_, _, hir) = flux_hir::lower_text(Path::new("main.rs"), text);
    let lowered: Vec<&str> = hir.diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(lowered, ["`core::cmp::NoSuchThing` is not supported yet"]);
    let typed = flux_ty::check_file(&hir);
    let found: Vec<&str> = typed
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        found,
        [
            "cannot find type `Unknown` in this scope",
            "the method `no_such_method` on `&str` is not supported yet",
        ]
    );
}

/// Associated types whose `impl` blocks define them by each other, twice
/// over, normalize in time: each is normalized once, and a cycle stops.
/// (rustc reports overflow, E0275, which flux does not yet.)
#[test]
fn cyclic_associated_types_terminate() {
    let text = "trait A { type X; }\n\
                trait B { type Y; }\n\
                impl<T> A for T { type X = (<T as B>::Y, <T as B>::Y); }\n\
                impl<T> B for T { type Y = (<T as A>::X, <T as A>::X); }\n\
                fn f(x: <i32 as A>::X) {}\n\
                fn main() {}\n";
    let (_, _, hir) = flux_hir::lower_text_bare("main.rs", text);
    flux_ty::check_file(&hir);
}

/// Type checking never panics on anything lowering produces: every prefix
/// of every parser fixture.
#[test]
fn checking_never_panics() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../flux-syntax/tests/data/parser");
    for sub in ["ok", "err"] {
        for entry in fs::read_dir(dir.join(sub)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for (i, _) in text.char_indices() {
                let (_, _, hir) = flux_hir::lower_text_bare("fuzz.rs", &text[..i]);
                flux_ty::check_file(&hir);
            }
        }
    }
}

/// The same over every file under `FLUX_CORPUS` (with the files of its
/// modules), and none takes too long for its size.
#[test]
#[ignore = "needs FLUX_CORPUS"]
fn corpus_checking_never_panics() {
    // Lowering and checking a large file alone takes at most 50 ns/B
    // (October 2026).
    const BUDGET: Budget = Budget::new(200, 1000.0);
    corpus::for_each_corpus_file("checked", BUDGET, |path, text| {
        let (db, root, hir) = flux_hir::lower_text_bare(path, text);
        flux_ty::check_file(&hir);
        (bytes_read(&db, root), ())
    });
}

/// The bytes of the files lowering `root` read: it and its modules' files.
fn bytes_read(db: &flux_hir::SourceDb, root: flux_hir::FileId) -> usize {
    (db.files())
        .filter(|&(id, _)| id >= root)
        .map(|(_, file)| file.text().len())
        .sum()
}

/// `core`'s bodies are lowered and checked only where programs reach
/// them, so check all of them here.
#[test]
fn core_is_clean() {
    let (_, _, hir) = flux_hir::lower_text("main.rs", "fn main() {}\n");
    assert!(hir.diagnostics.is_empty(), "{:?}", hir.diagnostics);
    for (id, f) in hir.items.functions.iter() {
        if f.has_body && !hir.is_program(id) {
            let lowered = hir.lower_core_body(id);
            assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
        }
    }
    let typed = flux_ty::check_file_all(&hir);
    assert!(typed.diagnostics.is_empty(), "{:?}", typed.diagnostics);
}
