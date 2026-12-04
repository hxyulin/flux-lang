mod flib_support;

use std::process::Command;

#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use scratch::Scratch;

fn scratch() -> Scratch {
    Scratch::new(std::env::temp_dir().join("flux-flib-tests"))
}

#[test]
fn library_output_contains_checked_metadata_and_one_object() {
    let scratch = scratch();
    let source = scratch.path().join("a.rs");
    std::fs::write(&source,"pub fn double(x: u32) -> u32 { x * 2 } pub fn identity<T>(x: T) -> T { x } pub const fn add(x: u32) -> u32 { x + 1 }").unwrap();
    let output = scratch.path().join("a.flib");
    let result = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["build", "--crate-type", "lib", "--crate-name", "a"])
            .arg(&source)
            .arg("-o")
            .arg(&output),
        "compile",
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let archive = flux_cli::flib::Archive::decode(&std::fs::read(&output).unwrap()).unwrap();
    assert!(archive.metadata.starts_with(b"FLUXMETA"));
    assert!(archive.object.as_ref().is_some_and(|o| !o.is_empty()));
    let metadata = scratch.path().join("check.flib");
    let result = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["build", "--crate-type", "lib", "--metadata-only"])
            .arg(&source)
            .arg("-o")
            .arg(&metadata),
        "compile",
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let archive = flux_cli::flib::Archive::decode(&std::fs::read(&metadata).unwrap()).unwrap();
    assert!(archive.object.is_none());
    std::fs::write(&source, "pub fn identity<T>(x: T) -> T { x }").unwrap();
    let generic = scratch.path().join("generic.flib");
    let result = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["build", "--crate-type", "lib"])
            .arg(&source)
            .arg("-o")
            .arg(&generic),
        "generic-only",
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let archive = flux_cli::flib::Archive::decode(&std::fs::read(&generic).unwrap()).unwrap();
    assert!(
        archive.object.is_some(),
        "generic-only library still needs an object-capable artifact"
    );
}

#[test]
fn erroneous_library_does_not_write_an_artifact() {
    let scratch = scratch();
    let source = scratch.path().join("bad.rs");
    std::fs::write(&source, "pub fn bad() -> u32 { true }").unwrap();
    let output = scratch.path().join("bad.flib");
    let result = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["build", "--crate-type", "lib"])
            .arg(&source)
            .arg("-o")
            .arg(&output),
        "compile",
    );
    assert!(!result.status.success());
    assert!(!output.exists());
    assert!(String::from_utf8_lossy(&result.stderr).contains("mismatched types"));
}

#[test]
fn projected_field_drop_survives_library_round_trip() {
    let scratch = scratch();
    let dir = scratch.path();
    std::fs::write(
        dir.join("graph.rs"),
        r#"
pub struct Entry;
impl Drop for Entry {
    fn drop(&mut self) { println!("drop"); }
}
pub struct Graph { pub entries: Vec<Entry> }
pub trait Node { type Data; }
pub struct Config<T: Node> { pub data: T::Data }
impl<T: Node<Data = Graph>> Config<T> {
    pub fn clear(&mut self) { self.data.entries = Vec::new(); }
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("main.rs"),
        r#"
use graph::{Config, Entry, Graph, Node};
struct Model;
impl Node for Model { type Data = Graph; }
fn main() {
    let mut config = Config::<Model> { data: Graph { entries: vec![Entry] } };
    config.clear();
    assert!(config.data.entries.is_empty());
    println!("cleared");
}
"#,
    )
    .unwrap();
    for args in [
        [
            "build",
            "graph.rs",
            "--crate-type",
            "lib",
            "-o",
            "graph.flib",
        ],
        [
            "build",
            "main.rs",
            "--extern",
            "graph=graph.flib",
            "-o",
            "program",
        ],
    ] {
        let result = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(dir)
                .args(args),
            "projected field drop",
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let result = flib_support::run(&mut Command::new(dir.join("program")), "run");
    assert!(result.status.success());
    assert_eq!(result.stdout, b"drop\ncleared\n");
}

#[test]
fn upstream_sized_bound_rules_out_auto_trait_overlap() {
    let scratch = scratch();
    let dir = scratch.path();
    std::fs::write(
        dir.join("main.rs"),
        r#"
use provider::{Guard, Select};

#[derive(Default)]
struct Handle<T: Default>(T);

impl<T: Default> Unpin for Handle<T> where for<'a> [()]: Guard {}
impl<T: Default> Select for Handle<T> {
    fn select() -> u32 { 2 }
}

fn main() { println!("{}", Handle::<u8>::select()); }
"#,
    )
    .unwrap();
    for (guard, expect_overlap) in [
        ("pub trait Guard: Sized {}", false),
        ("pub trait Guard {}", true),
    ] {
        std::fs::write(
            dir.join("provider.rs"),
            format!(
                "{guard}\n{}",
                r#"
pub trait Select { fn select() -> u32; }
impl<T: Default + Unpin> Select for T {
    fn select() -> u32 { 1 }
}
"#,
            ),
        )
        .unwrap();
        let provider = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(dir)
                .args([
                    "build",
                    "provider.rs",
                    "--crate-type",
                    "lib",
                    "-o",
                    "provider.flib",
                ]),
            "build coherence provider",
        );
        assert!(
            provider.status.success(),
            "{}",
            String::from_utf8_lossy(&provider.stderr)
        );
        let consumer = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(dir)
                .args([
                    "build",
                    "main.rs",
                    "--extern",
                    "provider=provider.flib",
                    "-o",
                    "program",
                ]),
            "build coherence consumer",
        );
        let stderr = String::from_utf8_lossy(&consumer.stderr);
        if expect_overlap {
            assert!(!consumer.status.success());
            assert!(stderr.contains("conflicting implementations"), "{stderr}");
        } else {
            assert!(consumer.status.success(), "{stderr}");
            let result = flib_support::run(&mut Command::new(dir.join("program")), "run");
            assert!(result.status.success());
            assert_eq!(result.stdout, b"2\n");
        }
    }
}

#[test]
fn opaque_associated_bounds_survive_library_round_trip() {
    let scratch = scratch();
    let dir = scratch.path();
    std::fs::write(
        dir.join("provider.rs"),
        r#"
use std::fmt::Display;
pub trait Get { type Item; fn get(self) -> Self::Item; }
struct Getter<'a>(&'a str);
impl<'a> Get for Getter<'a> {
    type Item = &'a str;
    fn get(self) -> Self::Item { self.0 }
}
pub fn getter<'a>(text: &'a str) -> impl Get<Item: Display + 'a> { Getter(text) }
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("main.rs"),
        r#"
use provider::Get;
fn render<'a>(text: &'a str) -> impl std::fmt::Display + 'a { provider::getter(text).get() }
fn main() {
    let text = String::from("opaque across crate");
    println!("{}", render(&text));
}
"#,
    )
    .unwrap();
    for args in [
        [
            "build",
            "provider.rs",
            "--crate-type",
            "lib",
            "-o",
            "provider.flib",
        ],
        [
            "build",
            "main.rs",
            "--extern",
            "provider=provider.flib",
            "-o",
            "program",
        ],
    ] {
        let result = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(dir)
                .args(args),
            "build opaque associated bounds",
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let result = flib_support::run(&mut Command::new(dir.join("program")), "run");
    assert!(result.status.success());
    assert_eq!(result.stdout, b"opaque across crate\n");
}

#[test]
fn metadata_only_dependencies_support_checking_and_reject_native_linking() {
    let s = scratch();
    std::fs::write(
        s.path().join("a.rs"),
        "pub const N: usize = 2; pub fn twice(x: u32) -> u32 { x * 2 }",
    )
    .unwrap();
    std::fs::write(
        s.path().join("b.rs"),
        "pub fn value() -> u32 { a::twice(a::N as u32) }",
    )
    .unwrap();
    std::fs::write(
        s.path().join("main.rs"),
        "fn main() { println!(\"{}\", a::twice(21)); }",
    )
    .unwrap();
    for args in [
        vec![
            "build",
            "a.rs",
            "--crate-type",
            "lib",
            "--metadata-only",
            "-o",
            "a.flib",
        ],
        vec![
            "build",
            "b.rs",
            "--crate-type",
            "lib",
            "--metadata-only",
            "--extern",
            "a=a.flib",
            "-o",
            "b.flib",
        ],
    ] {
        let output = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .current_dir(s.path())
                .args(args),
            "metadata-check",
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if s.path().join("a.rs").exists() {
            std::fs::remove_file(s.path().join("a.rs")).unwrap();
        }
    }
    let output = flib_support::run(
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .current_dir(s.path())
            .args(["build", "main.rs", "--extern", "a=a.flib", "-o", "program"]),
        "metadata-link-rejection",
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no native object"));
    assert!(!s.path().join("program").exists());
}

#[test]
fn outputs_never_replace_the_source_file() {
    let scratch = scratch();
    let source = scratch.path().join("prog");
    let text = "fn main() {}\n";
    std::fs::write(&source, text).unwrap();
    for args in [
        &["build", "prog"][..],
        &["build", "./prog", "-o", "prog"],
        &["build", "--crate-type", "lib", "prog", "-o", "prog"],
        &["test", "--no-run", "prog", "-o", "prog"],
    ] {
        let result = flib_support::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .args(args)
                .current_dir(scratch.path()),
            "overwrite",
        );
        assert!(!result.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("would be overwritten"), "{stderr}");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), text);
    }
}
