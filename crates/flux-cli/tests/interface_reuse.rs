//! Dependents of a library are reused after an edit that keeps its interface.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

const BASE: &str = "pub fn value() -> u32 { VALUE }\n\
                    pub fn generic<T: Into<u32>>(x: T) -> u32 { x.into() + GENERIC }\n";

/// `app` uses `mid`, which calls `base`'s function and instantiates its
/// generic function in its own code.
fn package(root: &Path) {
    for directory in ["src", "mid/src", "base/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let manifest = |name: &str, dependency: Option<&str>| {
        let mut text = format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n");
        if let Some(dependency) = dependency {
            text += &format!("[dependencies]\n{dependency}={{path='{dependency}'}}\n");
        }
        text
    };
    std::fs::write(root.join("Cargo.toml"), manifest("app", Some("mid"))).unwrap();
    std::fs::write(
        root.join("mid/Cargo.toml"),
        manifest("mid", None) + "[dependencies]\nbase={path='../base'}\n",
    )
    .unwrap();
    std::fs::write(root.join("base/Cargo.toml"), manifest("base", None)).unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['mid']\n\
         [[package]]\nname='base'\nversion='0.1.0'\n\
         [[package]]\nname='mid'\nversion='0.1.0'\ndependencies=['base']\n",
    )
    .unwrap();
    std::fs::write(
        root.join("mid/src/lib.rs"),
        "pub fn twice() -> u32 { base::value() * 2 }\n\
         pub fn small() -> u32 { base::generic(5u8) }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"{} {}\", mid::twice(), mid::small()); }\n",
    )
    .unwrap();
}

fn build(root: &Path, value: u32, generic: u32, release: bool) -> (String, String) {
    build_around(root, ("", ""), value, generic, release)
}

/// Builds with `around` before and after `base`'s source.
fn build_around(
    root: &Path,
    around: (&str, &str),
    value: u32,
    generic: u32,
    release: bool,
) -> (String, String) {
    let text = around.0.to_owned()
        + &BASE
            .replace("VALUE", &value.to_string())
            .replace("GENERIC", &generic.to_string())
        + around.1;
    build_source(root, &text, release)
}

/// Builds with `text` as `base`'s source.
fn build_source(root: &Path, text: &str, release: bool) -> (String, String) {
    std::fs::write(root.join("base/src/lib.rs"), text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command.args(["build", "--offline", "-j2", "--manifest-path"]);
    command.arg(root.join("Cargo.toml"));
    if release {
        command.arg("--release");
    }
    let output =
        support::process::run(&mut command, root, "build", Duration::from_secs(120)).completed();
    support::oracle::success(&output, "interface build");
    let profile = if release { "release" } else { "debug" };
    let run = Command::new(root.join("target/flux").join(profile).join("app"))
        .output()
        .unwrap();
    support::oracle::success(&run, "app");
    (
        String::from_utf8_lossy(&output.stderr).into_owned(),
        String::from_utf8(run.stdout).unwrap(),
    )
}

#[test]
fn body_edits_reuse_dependents_and_interface_edits_rebuild_them() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-interface-reuse"));
    let root = scratch.path();
    package(root);
    let (_, output) = build(root, 1, 10, false);
    assert_eq!(output, "2 15\n");

    // A body that dependents only call: `mid` stays, `app` relinks.
    let (stderr, output) = build(root, 3, 10, false);
    assert_eq!(output, "6 15\n");
    assert!(stderr.contains("Compiling base"), "{stderr}");
    assert!(!stderr.contains("Compiling mid"), "{stderr}");
    assert!(stderr.contains("Relinked app"), "{stderr}");

    // A body that adds generic instances to `base`'s object changes what
    // `app`'s object may import, so `app` compiles again.
    let added = BASE
        .replace("VALUE", "[1u64, 2].iter().copied().sum::<u64>() as u32")
        .replace("GENERIC", "10");
    let (stderr, output) = build_source(root, &added, false);
    assert_eq!(output, "6 15\n");
    assert!(stderr.contains("Compiling app"), "{stderr}");
    build(root, 3, 10, false);

    // A generic body, which `mid` compiled its own copy of.
    let (stderr, output) = build(root, 3, 20, false);
    assert_eq!(output, "6 25\n");
    assert!(stderr.contains("Compiling mid"), "{stderr}");
    assert!(!stderr.contains("Reused mid"), "{stderr}");

    // A line below every body moves no location that `mid`'s code reports.
    let (stderr, _) = build_around(root, ("", "// below\n"), 3, 20, false);
    assert!(!stderr.contains("Compiling mid"), "{stderr}");
    // A line above moves the overflow check's location in `mid`'s copy.
    let (stderr, _) = build_around(root, ("// above\n", "// below\n"), 3, 20, false);
    assert!(stderr.contains("Compiling mid"), "{stderr}");
    assert!(!stderr.contains("Reused mid"), "{stderr}");

    // Optimized dependents copy small bodies, so any edit rebuilds them.
    build(root, 3, 20, true);
    let (stderr, output) = build(root, 4, 20, true);
    assert_eq!(output, "8 25\n");
    assert!(stderr.contains("Compiling mid"), "{stderr}");
    assert!(!stderr.contains("Reused mid"), "{stderr}");
}

/// Runs `flux check` with `text` as `base`'s source and returns its stderr.
fn check_source(root: &Path, text: &str) -> String {
    std::fs::write(root.join("base/src/lib.rs"), text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command.args(["check", "--offline", "-j2", "--manifest-path"]);
    command.arg(root.join("Cargo.toml"));
    let output =
        support::process::run(&mut command, root, "check", Duration::from_secs(120)).completed();
    support::oracle::success(&output, "interface check");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A built program compiles its dependencies' closures, so a closure edit
/// reaches it. A check reads only the closures `mid` can name: one that
/// `mid` reaches through `impl Fn`, not one in an ordinary function.
#[test]
fn closure_edits_rebuild_programs_but_recheck_only_dependents_that_name_them() {
    for native in [false, true] {
        check_closure_edits(native);
    }
}

fn check_closure_edits(native: bool) {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-interface-closures"));
    let root = scratch.path();
    package(root);
    if native {
        std::fs::write(
            root.join("base/build.rs"),
            "fn main() { println!(\"cargo:rustc-link-lib=m\"); }\n",
        )
        .unwrap();
    }
    std::fs::write(
        root.join("mid/src/lib.rs"),
        "pub fn twice() -> u32 { base::value() * 2 }\n\
         pub fn small() -> u32 { base::adder()(5) }\n",
    )
    .unwrap();
    let source = |value: u32, added: u32| {
        format!(
            "pub fn value() -> u32 {{ [1u32, 2].iter().map(|x| x * {value}).sum() }}\n\
             pub fn adder() -> impl Fn(u32) -> u32 {{ |x| x + {added} }}\n"
        )
    };
    let (_, output) = build_source(root, &source(1, 10), false);
    assert_eq!(output, "6 15\n");
    let (_, output) = build_source(root, &source(2, 10), false);
    assert_eq!(output, "12 15\n");
    let (_, output) = build_source(root, &source(2, 20), false);
    assert_eq!(output, "12 25\n");

    check_source(root, &source(1, 10));
    let stderr = check_source(root, &source(2, 10));
    assert!(stderr.contains("Checking base"), "{stderr}");
    assert!(!stderr.contains("Checking mid"), "{stderr}");
    let stderr = check_source(root, &source(2, 20));
    assert!(stderr.contains("Checking mid"), "{stderr}");

    // Check after a closure edit, then build against the same source. A
    // whole-program build must use the new closure even if check reused mid.
    let stderr = check_source(root, &source(3, 20));
    assert!(!stderr.contains("Checking mid"), "{stderr}");
    let (_, output) = build_source(root, &source(3, 20), false);
    assert_eq!(output, "18 25\n");
}
