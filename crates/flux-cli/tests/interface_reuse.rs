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

    // An optimized program compiles its libraries' bodies itself. `mid` only
    // checks against `base`.
    build(root, 3, 20, true);
    for (value, generic, expected) in [(4, 20, "8 25\n"), (4, 30, "8 35\n")] {
        let (stderr, output) = build(root, value, generic, true);
        assert_eq!(output, expected);
        assert!(stderr.contains("Compiling base"), "{stderr}");
        assert!(!stderr.contains("Compiling mid"), "{stderr}");
    }
    let wider = BASE
        .replace("VALUE", "4")
        .replace("GENERIC", "30")
        .replace("T: Into<u32>", "T: Into<u32> + Copy");
    let (stderr, output) = build_source(root, &wider, true);
    assert_eq!(output, "8 35\n");
    assert!(stderr.contains("Compiling mid"), "{stderr}");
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

const REACHED: &str = r#"
macro_rules! forty { () => { 40 } }
#[macro_export] macro_rules! named { ($x:expr) => { $crate::value() + $x } }
mod inner {
    #[derive(Clone, Debug)] pub struct Part { pub size: u32 }
    impl Part { pub fn double(&self) -> u32 { self.size * 2 } }
    #[derive(Clone)] pub struct Count(pub u32);
    impl Iterator for Count {
        type Item = u32;
        fn next(&mut self) -> Option<u32> { self.0 = self.0.checked_sub(1)?; Some(self.0) }
    }
}
pub struct Whole { pub part: inner::Part }
pub trait Measure { const UNIT: u32; fn measure(&self) -> u32 { Self::UNIT } }
impl Measure for Whole { const UNIT: u32 = 3; fn measure(&self) -> u32 { self.part.double() * Self::UNIT } }
impl Whole { pub fn new(size: u32) -> Self { Self { part: inner::Part { size } } } }
const fn limit() -> u32 { 4 }
pub const LIMIT: usize = limit() as usize;
fn one() -> u32 { 1 }
pub static CALLS: [fn() -> u32; 2] = [one, value];
pub fn count() -> impl Iterator<Item = u32> + Clone { inner::Count(forty!()) }
pub fn value() -> u32 { 1 }
pub fn last<T: Measure>(x: &T) -> u32 { x.measure() + 1 }
"#;

const REACHED_MID: &str = r#"
pub fn twice() -> u32 {
    let whole = base::Whole::new(7);
    let parts = [whole.part.clone(); 1];
    base::last(&whole) + parts[0].double() + base::Measure::measure(&whole) + (base::CALLS[0])()
}
pub fn small() -> u32 { [1u32; base::LIMIT].iter().sum::<u32>() + base::count().sum::<u32>() + base::named!(5) }
"#;

/// Items that no dependent can reach do not cause checks or builds of
/// dependents, though they move the items that dependents use. Items that
/// they reach do, also without a name that they could write.
#[test]
fn unreachable_items_recheck_no_dependent() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-interface-unreachable"));
    let root = scratch.path();
    package(root);
    // A program that links a native library is compiled as a whole.
    std::fs::write(
        root.join("base/build.rs"),
        "fn main() { println!(\"cargo:rustc-link-lib=m\"); }\n",
    )
    .unwrap();
    std::fs::write(root.join("mid/src/lib.rs"), REACHED_MID).unwrap();
    let (_, expected) = build_source(root, REACHED, false);
    assert_eq!(expected, "100 790\n");
    // The first check after an edit writes artifacts apart from the build's.
    check_source(root, &REACHED.replace("{ 1 }", "{ 2 }"));
    check_source(root, REACHED);

    let unreachable = [
        "fn added(x: u32) -> u32 { x + 1 }\n",
        "#[derive(Clone, Debug, PartialEq)] struct Pair { a: u32 }\n",
        "enum Kind { One, Two(String) }\nimpl Kind { pub fn one() -> Self { Self::One } }\n",
        "trait Extra { fn extra(&self) -> u32; }\n\
         impl Extra for Whole { fn extra(&self) -> u32 { 1 } }\n",
        "struct Unit;\nimpl Measure for Unit { const UNIT: u32 = 9; }\n",
        "const LIST: &[u32] = &[1, 2, 3];\nstatic TABLE: [fn() -> u32; 1] = [value];\n",
        "impl Whole { fn hidden(&self) -> u32 { 1 } const HIDDEN: u32 = 2; }\n",
        "type Parts = Vec<inner::Part>;\nuse std::collections::BTreeMap as Map;\n",
        "pub(crate) mod texts {\n\
             pub fn text() -> String { format!(\"{}\", super::value()) }\n\
         }\n",
        "fn outer() -> u32 { fn nested() -> u32 { 3 } struct Local(u32); Local(nested()).0 }\n",
    ];
    for added in unreachable {
        let stderr = check_source(root, &(added.to_owned() + REACHED));
        assert!(stderr.contains("Checking base"), "{added}: {stderr}");
        assert!(!stderr.contains("Checking mid"), "{added}: {stderr}");
    }
    let moved = unreachable.concat() + REACHED;
    let (stderr, output) = build_source(root, &moved, false);
    assert!(!stderr.contains("Compiling mid"), "{stderr}");
    assert_eq!(output, expected);
    // A new `mid` refers to items behind the unreachable ones.
    let edited = REACHED_MID.to_owned() + "// edited\n";
    std::fs::write(root.join("mid/src/lib.rs"), edited).unwrap();
    let (stderr, output) = build_source(root, &moved, false);
    assert!(stderr.contains("Compiling mid"), "{stderr}");
    assert_eq!(output, expected);
    let (stderr, output) = build_source(root, REACHED, false);
    assert!(!stderr.contains("Compiling mid"), "{stderr}");
    assert_eq!(output, expected);
    check_source(root, REACHED);

    let mut source = REACHED.to_owned();
    for (from, to, result) in [
        ("pub trait", "pub fn added() {}\npub trait", None),
        ("pub size: u32", "pub size: u32, pub more: ()", None),
        ("pub fn double", "pub fn added() {} pub fn double", None),
        ("{ 4 }", "{ 5 }", Some("100 791\n")),
        ("UNIT: u32 = 3", "UNIT: u32 = 4", Some("128 791\n")),
        ("#[derive(Clone)]", "#[derive(Clone, Debug)]", None),
        (
            "pub const LIMIT",
            "impl From<Whole> for u32 { fn from(_: Whole) -> u32 { 1 } }\npub const LIMIT",
            None,
        ),
    ] {
        source = source.replacen(from, to, 1);
        if to.contains("more") {
            source = source.replace("Part { size }", "Part { size, more: () }");
        }
        let stderr = check_source(root, &source);
        assert!(stderr.contains("Checking mid"), "{to}: {stderr}");
        if let Some(result) = result {
            assert_eq!(build_source(root, &source, false).1, result, "{to}");
        }
    }
}
