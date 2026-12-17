//! Native tests compiled from untouched Rust test attributes.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;
fn run(root: &Path, label: &str, command: &mut Command) -> Output {
    support::process::run(command, root, label, Duration::from_secs(180)).completed()
}
fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn native_test_discovery_filters_and_failures() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/native-test-harness"),
    );
    let root = scratch.path();
    let source = r#"
fn main(){panic!("original main must not run");}
#[cfg(test)] mod private {
 use std::prelude::rust_2024::test as case;
 #[case] fn ordinary(){println!("captured-parent");std::thread::spawn(||println!("captured-child")).join().unwrap();assert_eq!(2+2,4);}
 #[std::prelude::v1::test] #[should_panic(expected="needle")] fn expected(){panic!("a needle");}
 #[test] #[should_panic="needle"] fn expected_value(){panic!("a needle");}
 #[test] #[ignore="negative control"] fn ignored(){panic!("failure");}
 #[test] fn result()->Result<(), &'static str>{Ok(())}
 macro_rules! generate{()=>{#[test] fn expanded(){}}} generate!();
 mod nested {#[test] fn child(){}}
}
mod external;
mod parallel {
 static B:std::sync::Barrier=std::sync::Barrier::new(2);
 #[test] #[ignore] fn a(){B.wait();}
 #[test] #[ignore] fn b(){B.wait();}
}
"#;
    std::fs::write(root.join("main.rs"), source).unwrap();
    std::fs::write(root.join("external.rs"), "#[test] fn loaded(){}\n").unwrap();
    let binary = root.join("tests");
    let build = run(
        root,
        "build",
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["test", "--no-run", "--fast-build"])
            .arg(root.join("main.rs"))
            .arg("-o")
            .arg(&binary),
    );
    success(&build);
    let list = run(root, "list", Command::new(&binary).arg("--list"));
    success(&list);
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("private::expanded: test"), "{text}");
    assert!(text.contains("private::nested::child: test"), "{text}");
    assert!(text.contains("external::loaded: test"), "{text}");
    assert!(text.contains("10 tests"), "{text}");
    let all = run(root, "all", &mut Command::new(&binary));
    success(&all);
    assert!(String::from_utf8_lossy(&all.stdout).contains("7 passed; 0 failed; 3 ignored"));
    assert!(!String::from_utf8_lossy(&all.stdout).contains("captured-parent"));
    assert!(
        all.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&all.stderr)
    );
    let show = run(
        root,
        "show",
        Command::new(&binary).args(["private::ordinary", "--exact", "--show-output"]),
    );
    success(&show);
    assert!(String::from_utf8_lossy(&show.stdout).contains("captured-child"));
    let parallel = run(
        root,
        "parallel",
        Command::new(&binary).args(["parallel::", "--include-ignored", "--test-threads", "2"]),
    );
    success(&parallel);
    let exact = run(
        root,
        "exact",
        Command::new(&binary).args(["private::ordinary", "--exact"]),
    );
    success(&exact);
    assert!(String::from_utf8_lossy(&exact.stdout).contains("1 passed; 0 failed"));
    let ignored = run(
        root,
        "ignored",
        Command::new(&binary).args(["private::ignored", "--exact", "--ignored"]),
    );
    assert_eq!(ignored.status.code(), Some(101));
    assert_eq!(
        std::fs::read_to_string(root.join("main.rs")).unwrap(),
        source
    );
    let no_std = root.join("no_std.rs");
    std::fs::write(
        &no_std,
        "#![no_std]\n#[test] fn adds(){assert_eq!(1+1,2);}\n",
    )
    .unwrap();
    let output = run(
        root,
        "no-std",
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .arg("test")
            .arg(&no_std)
            .arg("--fast-build"),
    );
    success(&output);
    std::fs::write(&no_std, "#![no_std]\n#[test] fn bad()->bool{true}\n").unwrap();
    let output = run(
        root,
        "bad-return",
        Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .arg("test")
            .arg(&no_std)
            .arg("--fast-build"),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Termination"));
}
#[test]
fn package_unit_integration_and_documentation_tests() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/package-test-harness"),
    );
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\n[package]\nname='harness-probe'\nversion='0.1.0'\nedition='2024'\n[features]\ndefault=['doc-feature']\ndoc-feature=[]\n[target.'cfg(unix)'.dev-dependencies]\nhelper={path='helper'}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='harness-probe'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("helper/src")).unwrap();
    std::fs::write(
        root.join("helper/Cargo.toml"),
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("helper/src/lib.rs"),
        "pub fn value()->u32{assert!(!cfg!(test));7}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        r#"
/// ```
/// # let x=2;
/// assert_eq!(harness_probe::sum(x,3),5);
/// assert_eq!(helper::value(),7);
/// assert!(cfg!(feature="doc-feature"));
/// assert_eq!(env!("CARGO_PKG_NAME"),"harness-probe");
/// assert!(std::fs::read_to_string("Cargo.toml").unwrap().contains("harness-probe"));
/// ```
/// ```should_panic
/// panic!("expected");
/// ```
/// ```no_run
/// panic!("must not execute");
/// ```
/// ```compile_fail
/// let x:u32="wrong";
/// ```
/// ```ignore
/// invalid_code();
/// ```
/// ```python
/// not rust
/// ```
pub fn sum(a:u32,b:u32)->u32{a+b}
#[cfg(test)] mod unit {#[test] fn works(){assert_eq!(super::sum(1,2),3);assert_eq!(helper::value(),7);}}
"#,
    )
    .unwrap();
    std::fs::write(root.join("src/example.md"), "```no_run\nloop {}\n```\n").unwrap();
    let extra = r####"
#[doc = r#"```rust
assert!(true);
```"#]
pub fn raw_doc(){}
#[doc = include_str!("example.md")]
pub fn included_doc(){}
/// ```
/// let x=2;
#[doc="assert_eq!(x,2);"]
/// ```
pub fn mixed_docs(){}
#[cfg(doctest)] mod documentation_only {
 /// ```
 /// assert!(!cfg!(doctest));
 /// ```
 pub fn f(){}
}
/// ```no_run
/// #![allow(unused)]
/// let _value=std::fs::read_to_string("not-run")?;
/// # Ok::<(),std::io::Error>(())
/// ```
pub fn fallible_doc(){}
/// ```edition2015
/// extern crate harness_probe;
/// fn main(){assert_eq!(harness_probe::sum(1,2),3);}
/// ```
pub fn explicit_entry(){}
#[cfg(any())]
/// ```
/// this deliberately invalid code must not be compiled
/// ```
pub fn disabled_code(){}
/// Indented examples run, unlike continued list text:
///
///     assert_eq!(harness_probe::sum(1, 1), 2);
///
/// - item
///
///     not an example
///
/// > ```standalone_crate
/// > assert!(true);
/// > ```
pub fn block_forms(){}
/// ```
/// let result=Ok::<u32,()>(1);
/// assert_eq!(result,Ok(1));
pub fn unclosed_result_value(){}
/// ```test_harness
/// #[test]
/// fn inner(){}
/// ```
pub fn harness_example(){}
#[cfg(debug_assertions)]
/// ```
/// this example belongs only to debug-assertion builds
/// ```
pub fn debug_only_documentation(){}
"####;
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(root.join("src/lib.rs"))
        .unwrap()
        .write_all(extra.as_bytes())
        .unwrap();
    std::fs::write(
        root.join("tests/integration.rs"),
        r#"#[test] fn external(){assert_eq!(harness_probe::sum(1,2),3);}
#[test] fn cargo_environment(){
    let output=std::process::Command::new(env!("CARGO_BIN_EXE_harness-probe")).output().unwrap();
    assert_eq!(output.stdout,b"binary\n");
    assert_eq!(std::env::var("CARGO_PKG_NAME").unwrap(),"harness-probe");
    assert!(std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("Cargo.toml").is_file());
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main(){println!(\"binary\");}\n",
    )
    .unwrap();
    let output = run(
        root,
        "package",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["test", "--offline", "--fast-build", "--manifest-path"])
            .arg(root.join("Cargo.toml")),
    );
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("test unit::works ... ok"), "{stdout}");
    assert!(stdout.contains("test external ... ok"), "{stdout}");
    assert!(stdout.contains("test cargo_environment ... ok"), "{stdout}");
    assert!(
        stdout.contains("doctest result: 14 passed; 0 failed; 1 ignored"),
        "{stdout}"
    );
    // JIT images stand in for the harnesses and for the binary that
    // `cargo_environment` starts.
    let jit = run(
        root,
        "package-jit",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["test", "--offline", "--jit", "--tests", "--manifest-path"])
            .arg(root.join("Cargo.toml")),
    );
    success(&jit);
    let stdout = String::from_utf8_lossy(&jit.stdout);
    assert!(stdout.contains("test unit::works ... ok"), "{stdout}");
    assert!(stdout.contains("test cargo_environment ... ok"), "{stdout}");
    let binary = root.join("target/flux/debug/harness-probe");
    assert!(std::fs::read(&binary).unwrap().starts_with(b"#!"));
    let ran = run(
        root,
        "run-jit",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["run", "--offline", "--jit", "--manifest-path"])
            .arg(root.join("Cargo.toml")),
    );
    success(&ran);
    assert!(String::from_utf8_lossy(&ran.stdout).ends_with("binary\n"));
    let build_jit = || {
        run(
            root,
            "build-jit-again",
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--jit",
                    "--timings",
                    "--manifest-path",
                ])
                .arg(root.join("Cargo.toml")),
        )
    };
    let verify_image = || {
        let output = run(root, "jit-image", &mut Command::new(&binary));
        success(&output);
        assert_eq!(output.stdout, b"binary\n");
    };
    let fresh = build_jit();
    success(&fresh);
    let stderr = String::from_utf8_lossy(&fresh.stderr);
    assert!(
        stderr.contains("Fresh harness_probe") && !stderr.contains("Compiling harness_probe"),
        "{stderr}"
    );
    verify_image();
    std::fs::write(&binary, b"invalid image").unwrap();
    let rebuilt = build_jit();
    success(&rebuilt);
    let stderr = String::from_utf8_lossy(&rebuilt.stderr);
    assert!(stderr.contains("jit image"), "{stderr}");
    verify_image();
    let docs = run(
        root,
        "docs-only",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args([
                "test",
                "--offline",
                "--fast-build",
                "--doc",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml")),
    );
    success(&docs);
    assert!(!String::from_utf8_lossy(&docs.stdout).contains("test unit::works"));
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn sum(a:u32,b:u32)->u32{let _=helper::value();a+b}\n",
    )
    .unwrap();
    let invalid = run(
        root,
        "dev-leak",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args([
                "test",
                "--offline",
                "--fast-build",
                "--test",
                "integration",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml")),
    );
    assert!(
        !invalid.status.success(),
        "dev dependency leaked into the ordinary library"
    );
    std::fs::write(
        root.join("src/lib.rs"),
        "/// ```compile_fail\n/// invalid_example();\n/// ```\npub fn documented(){}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("helper/src/lib.rs"),
        "pub fn value()->u32{missing_name}\n",
    )
    .unwrap();
    let bad_dependency = run(
        root,
        "doc-dependency-error",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args([
                "test",
                "--offline",
                "--fast-build",
                "--doc",
                "-j1",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml")),
    );
    assert!(!bad_dependency.status.success());
    assert!(
        !String::from_utf8_lossy(&bad_dependency.stdout).contains("doctest result:"),
        "dependency failure was counted as a compile_fail result"
    );
    assert!(String::from_utf8_lossy(&bad_dependency.stderr).contains("missing_name"));
}

#[test]
fn package_tests_follow_target_settings() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/package-test-targets"),
    );
    let root = scratch.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers=['macros']\n[package]\nname='settings'\nversion='0.1.0'\nedition='2024'\n\
         [lib]\ntest=false\ndoctest=false\n[[test]]\nname='directory'\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='macros'\nversion='0.1.0'\n[[package]]\nname='settings'\nversion='0.1.0'\n",
    );
    write(
        "src/lib.rs",
        "/// ```\n/// panic!();\n/// ```\npub fn f(){}\n#[test] fn disabled(){panic!()}\n",
    );
    write("tests/directory/main.rs", "#[test] fn in_directory(){}\n");
    write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    write(
        "macros/src/lib.rs",
        "use proc_macro::TokenStream;\n#[proc_macro] pub fn two(_:TokenStream)->TokenStream{\"2\".parse().unwrap()}\n",
    );
    write(
        "macros/tests/expands.rs",
        "#[test] fn expands(){assert_eq!(macros::two!(),2);}\n",
    );
    let output = run(
        root,
        "target-settings",
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args([
                "test",
                "--offline",
                "--fast-build",
                "--workspace",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml")),
    );
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("test in_directory ... ok"), "{stdout}");
    assert!(stdout.contains("test expands ... ok"), "{stdout}");
}

/// Every executable of a package builds before the first test runs, and those
/// whose libraries exist build beside each other. Each must still be its own
/// program, also where two packages name a test alike.
#[test]
fn several_executables_build_beside_each_other() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/package-several-executables"),
    );
    let root = scratch.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers=['other']\n[package]\nname='several'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "other/Cargo.toml",
        "[package]\nname='other'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='other'\nversion='0.1.0'\n[[package]]\nname='several'\nversion='0.1.0'\n",
    );
    write("src/lib.rs", "pub fn value() -> u32 { 7 }\n");
    // A program that links a native library uses its libraries in another form.
    write(
        "build.rs",
        "fn main() { println!(\"cargo:rustc-link-arg-bin=c=-lz\"); }\n",
    );
    write("other/src/lib.rs", "pub fn value() -> u32 { 8 }\n");
    let names = ["a", "b", "c", "d", "e"];
    for name in names {
        write(
            &format!("src/bin/{name}.rs"),
            &format!("fn main() {{ println!(\"{name} {{}}\", several::value()); }}\n"),
        );
        write(
            &format!("tests/{name}.rs"),
            &format!(
                "#[test] fn {name}_is_itself() {{\n\
                     assert_eq!(several::value(), 7);\n\
                     for name in [\"a\", \"e\"] {{\n\
                         let program = std::path::Path::new(env!(\"CARGO_BIN_EXE_{name}\")).with_file_name(name);\n\
                         assert!(program.is_file(), \"every executable is built before a test runs\");\n\
                     }}\n\
                 }}\n"
            ),
        );
    }
    write(
        "other/tests/a.rs",
        "#[test] fn other_a_is_itself() { assert_eq!(other::value(), 8); }\n",
    );
    let flux = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(args)
            .args(["--offline", "--workspace", "--jobs=6"])
            .env("FLUX_DAEMON", "0")
            .current_dir(root);
        support::process::run(&mut command, root, args[0], Duration::from_secs(120)).completed()
    };
    for (profile, directory) in [(&[][..], "debug"), (&["--release"][..], "release")] {
        let output = flux(&[&["build"][..], profile].concat());
        support::oracle::success(&output, "several programs");
        for name in names {
            let program = root.join("target/flux").join(directory).join(name);
            let output = Command::new(program).output().unwrap();
            assert_eq!(output.stdout, format!("{name} 7\n").as_bytes());
        }
        let output = flux(&[&["build"][..], profile].concat());
        support::oracle::success(&output, "several fresh programs");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Compiling"));
    }

    // A check covers every program too, and names the one with the error.
    let checked = |value: &str| {
        let text = format!("fn main() {{ let _value: u32 = {value}; }}\n");
        write("src/bin/d.rs", &text);
        flux(&["check"])
    };
    support::oracle::success(&checked("1"), "check of several programs");
    let output = checked("\"\"");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("src/bin/d.rs"), "{stderr}");
    support::oracle::success(&checked("2"), "check after the fix");

    let output = flux(&["test"]);
    support::oracle::success(&output, "several tests");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut rest = &*stdout;
    for name in names {
        let line = format!("test {name}_is_itself ... ok");
        rest = (rest.split_once(&line))
            .unwrap_or_else(|| panic!("no `{line}` in its place in {stdout}"))
            .1;
    }
    assert!(stdout.contains("test other_a_is_itself ... ok"), "{stdout}");

    // As with Cargo, no test runs when one does not compile.
    write("tests/d.rs", "#[test] fn d() { let x: u32 = \"\"; }\n");
    let output = flux(&["test"]);
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("test a_is_itself"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mismatched types"), "{stderr}");
}
