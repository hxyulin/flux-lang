//! Compile-only ownership/marker/lifetime contracts. Invalid Rust is never run.
mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

fn bounded(dir: &Path, name: &str, command: &mut Command) -> Output {
    support::process::run(command, dir, name, Duration::from_secs(60)).completed()
}

#[test]
fn compile_only_contracts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("out/once-lock/contracts");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body, accepts) in [
        (
            "markers",
            "fn send<T: Send>() {} fn sync<T: Sync>() {} fn f() { send::<OnceLock<Cell<u32>>>(); send::<OnceLock<usize>>(); sync::<OnceLock<usize>>(); }",
            true,
        ),
        (
            "not_sync",
            "fn sync<T: Sync>() {} fn f() { sync::<OnceLock<Cell<u32>>>(); }",
            false,
        ),
        (
            "not_send",
            "fn send<T: Send>() {} fn f() { send::<OnceLock<*mut u8>>(); }",
            false,
        ),
        (
            "sync_requires_send",
            "struct N(*mut u8); unsafe impl Sync for N {} fn sync<T: Sync>() {} fn f() { sync::<OnceLock<N>>(); }",
            false,
        ),
        (
            "borrowed",
            "fn f<'a>(x: &'a u32) { let c = OnceLock::new(); assert_eq!(**c.get_or_init(|| x), *x); }",
            true,
        ),
        (
            "invariant",
            "fn f<'a, 'b: 'a>(x: OnceLock<&'b u32>) -> OnceLock<&'a u32> { x }",
            false,
        ),
        (
            "equal",
            "fn f<'a: 'b, 'b: 'a>(x: OnceLock<&'b u32>) -> OnceLock<&'a u32> { x }",
            true,
        ),
        (
            "escape",
            "fn f() -> &'static u32 { let c = OnceLock::new(); c.get_or_init(|| 5) }",
            false,
        ),
        (
            "payload_escape",
            "fn f() -> OnceLock<&'static u32> { let x = 5; let c = OnceLock::new(); c.get_or_init(|| &x); c }",
            false,
        ),
        (
            "drop_borrowed",
            "fn f() { let c = OnceLock::new(); let r = c.get_or_init(|| 5); drop(c); println!(\"{}\", r); }",
            false,
        ),
        (
            "not_copy",
            "fn f() { let c: OnceLock<u32> = OnceLock::new(); let d = c; drop(c); drop(d); }",
            false,
        ),
        ("sized", "fn f(x: &OnceLock<[u32]>) {}", false),
        (
            "reference_may_dangle",
            "fn f() { let cell; { let value = 1; cell = OnceLock::from(&value); } }",
            true,
        ),
        (
            "owned_destructor_keeps_reference_live",
            "struct Guard<'a>(&'a u32); impl Drop for Guard<'_> { fn drop(&mut self) { println!(\"{}\", self.0); } } fn f() { let cell; { let value = 1; cell = OnceLock::from(Guard(&value)); } }",
            false,
        ),
        (
            "fn_once",
            "fn f() { let c = OnceLock::new(); let s = String::from(\"x\"); c.get_or_init(|| s); }",
            true,
        ),
    ] {
        if !support::cases::selected(name) {
            continue;
        }
        let file = dir.join(format!("{name}.rs"));
        std::fs::write(
            &file,
            format!("use std::sync::OnceLock; use std::cell::Cell;\n{body}\nfn main() {{}}\n"),
        )
        .unwrap();
        for compiler in ["rustc", "flux"] {
            let mut cmd = if compiler == "rustc" {
                let mut c = Command::new("rustc");
                c.args(["--edition=2024", "--emit=metadata", "-o"])
                    .arg(dir.join(format!("{name}.rmeta")));
                c
            } else {
                let mut c = Command::new(env!("CARGO_BIN_EXE_fluxc"));
                c.arg("mir");
                c
            };
            let output = bounded(&dir, &format!("{name}-{compiler}"), cmd.arg(&file));
            assert_eq!(
                output.status.success(),
                accepts,
                "{name} {compiler}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn actual_implementation_host_unwind_and_contention() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let dir = root.join("out/once-lock/host");
    std::fs::create_dir_all(&dir).unwrap();
    let source = format!(
        "{}\n{}",
        host_sources(&root, &dir),
        include_str!("fixtures/once_lock/host.rs.txt")
    );
    let file = dir.join("host.rs");
    std::fs::write(&file, source).unwrap();
    for optimized in [false, true] {
        let exe = dir.join(format!("host-{optimized}"));
        let mut cmd = Command::new("rustc");
        cmd.args(["--edition=2024", "-o"]).arg(&exe).arg(&file);
        if optimized {
            cmd.arg("-O");
        }
        let output = bounded(&dir, "compile", &mut cmd);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = bounded(&dir, &format!("run-{optimized}"), &mut Command::new(exe));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn host_sources(root: &Path, directory: &Path) -> String {
    let sources = root.join("library/std/src/sync");
    let once_lock = support::stable_once_lock_source(&sources.join("once_lock.rs"), directory);
    format!(
        r#"
extern crate alloc as alloc_crate;
use std::time;
#[path = {:?}] mod futex;
#[path = {:?}] mod native;
#[path = {:?}] mod once;
#[path = {:?}] mod once_lock;
use once_lock::OnceLock;
"#,
        sources.join("futex.rs"),
        sources.join("native.rs"),
        sources.join("once.rs"),
        once_lock,
    )
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn sequential_oracle_in_both_modes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let dir = root.join("out/once-lock/sequential-oracles");
    std::fs::create_dir_all(&dir).unwrap();
    let file = root.join("tests/run/once_lock.rs");
    for optimized in [false, true] {
        let mut results = Vec::new();
        for compiler in ["rustc", "flux"] {
            let exe = dir.join(format!("{compiler}-{optimized}"));
            let mut cmd = if compiler == "rustc" {
                let mut c = Command::new("rustc");
                c.args([
                    "--edition=2024",
                    "-C",
                    "panic=abort",
                    "-C",
                    "overflow-checks=off",
                ]);
                c
            } else {
                let mut c = Command::new(env!("CARGO_BIN_EXE_fluxc"));
                c.arg("build");
                c
            };
            cmd.arg(&file).arg("-o").arg(&exe);
            if optimized {
                cmd.arg("-O");
            }
            let output = bounded(&dir, &format!("compile-{compiler}-{optimized}"), &mut cmd);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let output = bounded(
                &dir,
                &format!("run-{compiler}-{optimized}"),
                &mut Command::new(&exe),
            );
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.stderr.is_empty());
            assert_eq!(output.stdout, b"once-lock 41 owned 2 73 11\n");
            results.push(output.stdout);
        }
        assert_eq!(results[0], results[1]);
    }
}

#[test]
fn once_host_poisoning_and_force_recovery() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-once-host"));
    let file = scratch.path().join("main.rs");
    std::fs::write(
        &file,
        format!(
            r#"{}
use once::Once;
fn main() {{
    let once=Once::new();
    assert!(std::panic::catch_unwind(||once.call_once(||panic!("initialization failed"))).is_err());
    assert!(!once.is_completed());
    assert!(std::panic::catch_unwind(||once.call_once(||panic!("must remain poisoned"))).is_err());
    once.call_once_force(|state|assert!(state.is_poisoned()));
    assert!(once.is_completed());
    once.call_once(||panic!("must not run twice"));
}}
"#,
            host_sources(&root, scratch.path())
        ),
    )
    .unwrap();
    let binary = scratch.path().join("host");
    let output = bounded(
        scratch.path(),
        "compile-once",
        Command::new("rustc")
            .args(["--edition=2024"])
            .arg(&file)
            .arg("-o")
            .arg(&binary),
    );
    support::oracle::success(&output, "compile Once implementation");
    let output = bounded(scratch.path(), "run-once", &mut Command::new(binary));
    support::oracle::success(&output, "Once poison recovery");
}
