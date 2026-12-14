//! A package graph that reads dependency MIR on first use builds the
//! executable that eager loading builds, and follows an edited dependency.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::fmt::Write;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

const FORMS: usize = 3000;
const CLOSURES: usize = 160;

/// `app` uses `base`, which uses `leaf`. A native link request in `leaf`
/// makes `app` a whole program, so `base` and `app` both load dependency
/// metadata without objects. `app` has a library and an executable, which
/// can start from the dependencies its library loaded.
fn package(root: &Path) {
    for directory in ["src", "base/src", "leaf/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbase={path='base'}\nleaf={path='leaf'}\n",
    );
    write(
        "base/Cargo.toml",
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nleaf={path='../leaf'}\n",
    );
    write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\nbuild='build.rs'\n",
    );
    write(
        "leaf/build.rs",
        "fn main() { println!(\"cargo:rustc-link-lib=framework=CoreFoundation\"); }\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base','leaf']\n\
         [[package]]\nname='base'\nversion='0.1.0'\ndependencies=['leaf']\n\
         [[package]]\nname='leaf'\nversion='0.1.0'\n",
    );
    write(
        "src/main.rs",
        "fn main() {\n\
             let wide = leaf::FORMS.iter().filter(|form| form.wide).count();\n\
             let names: usize = leaf::FORMS.iter().map(|form| form.name.len()).sum();\n\
             println!(\"{} {} {} {wide} {names}\", app::value(5), app::value(1234), base::FIRST);\n\
         }\n",
    );
}

fn library(root: &Path, extra: u32) {
    let text = format!("pub fn value(index: usize) -> u32 {{ base::value(index) + {extra} }}\n");
    std::fs::write(root.join("src/lib.rs"), text).unwrap();
}

fn base(root: &Path, extra: u32) {
    std::fs::write(
        root.join("base/src/lib.rs"),
        format!(
            "use leaf::Kind;\n\
             pub const FIRST: u32 = leaf::SCALES[7] + leaf::SCALES[4999];\n\
             pub fn value(index: usize) -> u32 {{\n\
                 let form = &leaf::FORMS[index];\n\
                 let kind = match form.kind {{\n\
                     Kind::Reg(register) => register as u32,\n\
                     Kind::Imm(value) => value as u32,\n\
                     Kind::Absent => 0,\n\
                 }};\n\
                 kind + leaf::SCALES[index] + form.name.len() as u32\n\
                     + leaf::closures(index as u32) + (leaf::CALLS[1])(2) + {extra}\n\
             }}\n"
        ),
    )
    .unwrap();
}

/// `leaf`: a large static of enum data, a large constant table, a static of
/// function pointers and enough closures for an indexed closure section.
fn leaf(root: &Path, scale: u32, name: &str) {
    let mut text = String::from(
        "#[derive(Clone, Copy)]\npub enum Kind { Reg(u8), Imm(u16), Absent }\n\
         pub struct Form { pub name: &'static str, pub kind: Kind, pub wide: bool }\n\
         fn double(x: u32) -> u32 { x * 2 }\nfn triple(x: u32) -> u32 { x * 3 }\n\
         pub static CALLS: [fn(u32) -> u32; 2] = [double, triple];\n",
    );
    writeln!(text, "pub static FORMS: [Form; {FORMS}] = [").unwrap();
    for index in 0..FORMS {
        let kind = match index % 3 {
            0 => format!("Kind::Reg({})", index % 200),
            1 => format!("Kind::Imm({})", index + 300),
            _ => "Kind::Absent".to_owned(),
        };
        let name = if index == 5 {
            name.to_owned()
        } else {
            format!("form{index}")
        };
        writeln!(
            text,
            "    Form {{ name: \"{name}\", kind: {kind}, wide: {} }},",
            index % 2 == 0
        )
        .unwrap();
    }
    text.push_str("];\npub const SCALES: [u32; 5000] = [\n");
    for index in 0..5000u32 {
        write!(text, "{},", index * scale).unwrap();
    }
    text.push_str("];\n");
    for index in 0..CLOSURES {
        writeln!(
            text,
            "fn closure_{index}(x: u32) -> u32 {{ let add = |y: u32| y + {index}; add(x) }}"
        )
        .unwrap();
    }
    text.push_str("pub fn closures(x: u32) -> u32 {\n    let mut sum = 0u32;\n");
    for index in 0..CLOSURES {
        writeln!(text, "    sum = sum.wrapping_add(closure_{index}(x));").unwrap();
    }
    text.push_str("    sum\n}\n");
    std::fs::write(root.join("leaf/src/lib.rs"), text).unwrap();
}

fn flux(root: &Path, action: &str, deferred: bool, label: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args([action, "--offline", "-j2", "--timings"])
        .current_dir(root)
        .env("FLUX_DAEMON", "0")
        .env("CARGO_PROFILE_DEV_PANIC", "abort")
        .env_remove("FLUX_DEFER_DEPENDENCY_MIR");
    if deferred {
        command.env("FLUX_DEFER_DEPENDENCY_MIR", "1");
    }
    support::process::run(&mut command, root, label, Duration::from_secs(300)).completed()
}

fn run(root: &Path) -> String {
    let result = Command::new(root.join("target/flux/debug/app"))
        .output()
        .unwrap();
    support::oracle::success(&result, "run the executable");
    String::from_utf8(result.stdout).unwrap()
}

/// Whether the executable started from the dependencies its library loaded.
fn shares_dependencies(output: &Output) -> bool {
    String::from_utf8_lossy(&output.stderr).contains("loaded dependency archives for app")
}

/// The `read/total` counts of the last `label` line in a timings report.
fn counts(output: &Output, label: &str) -> Option<(usize, usize)> {
    let text = String::from_utf8_lossy(&output.stderr);
    let line = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(label))?;
    let (read, total) = line.trim().split_once('/')?;
    Some((read.parse().ok()?, total.parse().ok()?))
}

#[test]
fn deferred_dependency_mir_builds_the_eager_executable_and_follows_edits() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-deferred-mir"));
    let root = scratch.path();
    package(root);
    leaf(root, 2, "form5");
    base(root, 0);
    library(root, 0);

    let eager = flux(root, "build", false, "eager build");
    support::oracle::success(&eager, "eager build");
    if cfg!(debug_assertions) {
        assert_eq!(counts(&eager, "dependency value groups read"), None);
        assert!(!shares_dependencies(&eager));
    }
    let expected = run(root);
    let executable = std::fs::read(root.join("target/flux/debug/app")).unwrap();
    // value(5): Absent, 10, "form5", the closures of 5, triple(2).
    let closures: u32 = (0..CLOSURES as u32).map(|index| 5 + index).sum();
    let value = 10 + 5 + closures + 6;
    assert!(
        expected.starts_with(&format!("{value} ")),
        "{expected} {value}"
    );

    std::fs::remove_dir_all(root.join("target")).unwrap();
    let deferred = flux(root, "build", true, "deferred build");
    support::oracle::success(&deferred, "deferred build");
    // The executable job reads the statics it emits, and no closure of
    // `leaf` before lowering reaches one.
    let (read, groups) = counts(&deferred, "dependency value groups read").unwrap();
    assert!(read >= 1 && groups >= 2, "{read}/{groups}");
    let (_, groups) = counts(&deferred, "dependency closure groups read").unwrap();
    assert!(groups >= 1);
    assert!(shares_dependencies(&deferred));
    assert_eq!(run(root), expected);
    assert_eq!(
        std::fs::read(root.join("target/flux/debug/app")).unwrap(),
        executable,
        "deferred loading changed the executable"
    );

    // An edit of the consumer reads the unchanged dependency again.
    base(root, 100);
    let edited = flux(root, "build", true, "deferred consumer edit");
    support::oracle::success(&edited, "deferred consumer edit");
    assert!(run(root).starts_with(&format!("{} ", value + 100)));

    // An edit of the package library gives the executable a new graph.
    library(root, 1000);
    let edited = flux(root, "build", true, "deferred library edit");
    support::oracle::success(&edited, "deferred library edit");
    assert!(shares_dependencies(&edited));
    assert!(run(root).starts_with(&format!("{} ", value + 1100)));
    library(root, 0);

    // An edited dependency is decoded again: its data and closures are current.
    leaf(root, 3, "renamed-form");
    let changed = flux(root, "build", true, "deferred dependency edit");
    support::oracle::success(&changed, "deferred dependency edit");
    let after = run(root);
    let value = 15 + "renamed-form".len() as u32 + closures + 6 + 100;
    let first = 7 * 3 + 4999 * 3;
    let mut fields = after.split(' ');
    assert_eq!(fields.next(), Some(value.to_string().as_str()), "{after}");
    assert_eq!(fields.nth(1), Some(first.to_string().as_str()), "{after}");
    let lazily = std::fs::read(root.join("target/flux/debug/app")).unwrap();
    std::fs::remove_dir_all(root.join("target")).unwrap();
    support::oracle::success(
        &flux(root, "build", false, "eager rebuild"),
        "eager rebuild",
    );
    assert_eq!(run(root), after);
    assert_eq!(
        std::fs::read(root.join("target/flux/debug/app")).unwrap(),
        lazily,
        "an edit under deferred loading changed the executable"
    );

    // A check reads only what the edited crate names, and still reports
    // what the dependency's signatures rule out.
    base(root, 7);
    let checked = flux(root, "check", true, "deferred check");
    support::oracle::success(&checked, "deferred check");
    let source = root.join("base/src/lib.rs");
    let text = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, text.replace("leaf::SCALES[7]", "leaf::FORMS[7]")).unwrap();
    let rejected = flux(root, "check", true, "deferred check error");
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("cannot add `u32` to `Form`"),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
}
