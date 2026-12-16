//! Panicking destructors and operands leave the same values to drop as in rustc.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;
use std::{path::Path, process::Command, time::Duration};

#[test]
fn panicking_drops_match_rustc() {
    compare(
        "destructors",
        include_str!("fixtures/unwind_drop_order/destructors.rs.txt"),
    );
}

#[test]
fn abandoned_operands_match_rustc() {
    compare(
        "operands",
        include_str!("fixtures/unwind_drop_order/operands.rs.txt"),
    );
}

#[test]
fn unfinished_results_match_rustc() {
    compare(
        "result-slots",
        include_str!("fixtures/unwind_drop_order/result_slots.rs.txt"),
    );
}

fn compare(name: &str, text: &str) {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../out/unwind-drop-order/{name}")),
    );
    let root = scratch.path();
    let source = root.join("case.rs");
    std::fs::write(&source, text).unwrap();
    let run = |command: &mut Command, label: &str| {
        let output =
            support::process::run(command, root, label, Duration::from_secs(60)).completed();
        support::oracle::success(&output, label);
        output.stdout
    };
    let build = |compiler: &mut Command, args: &[&str], name: &str| {
        let program = root.join(name);
        run(
            (compiler.args(args))
                .args(["-C", "panic=unwind", "-o"])
                .arg(&program)
                .arg(&source),
            name,
        );
        String::from_utf8(run(&mut Command::new(&program), name)).unwrap()
    };
    let expected = build(&mut Command::new("rustc"), &["--edition=2024"], "rustc");
    let fluxc = || Command::new(env!("CARGO_BIN_EXE_fluxc"));
    assert_eq!(build(&mut fluxc(), &["build"], "flux"), expected);
    assert_eq!(build(&mut fluxc(), &["build", "-O"], "flux-O"), expected);
}
