//! What the linker does to an executable follows the build profile.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use object::{Object, ObjectSymbol};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const SOURCE: &str = "\
#[inline(never)] fn first(x: u32) -> u32 { x.wrapping_mul(3).rotate_left(5) ^ 0x55 }
#[inline(never)] fn second(x: u32) -> u32 { x.wrapping_mul(3).rotate_left(5) ^ 0x55 }
fn main() {
    let calls: [fn(u32) -> u32; 2] = std::hint::black_box([first, second]);
    println!(\"{} {}\", calls[0](1), calls[1](1));
    println!(\"{}\", calls[0] as usize == calls[1] as usize);
}
";

fn build(root: &Path, profile: &str, arguments: &[&str]) -> String {
    std::fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname='link-profile'\nversion='0.1.0'\nedition='2024'\n\
             [dependencies]\nbase={{path='base'}}\n{profile}"
        ),
    )
    .unwrap();
    let output = support::process::run(
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["build", "--offline", "--timings"])
            .args(arguments)
            .current_dir(root)
            .env("FLUX_DAEMON", "0"),
        root,
        "build-link-profile",
        Duration::from_secs(120),
    )
    .completed();
    support::oracle::success(&output, "build");
    String::from_utf8(output.stderr).unwrap()
}

/// How many local symbols name code, and whether the two equal functions
/// share an address.
fn inspect(executable: &Path) -> (usize, bool) {
    let bytes = std::fs::read(executable).unwrap();
    let locals = object::File::parse(&*bytes)
        .unwrap()
        .symbols()
        .filter(|symbol| {
            symbol.is_definition()
                && symbol.kind() == object::SymbolKind::Text
                && symbol.name().is_ok_and(|name| name.contains("first"))
        })
        .count();
    let output = Command::new(executable).output().unwrap();
    support::oracle::success(&output, "program");
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("53 53"));
    (locals, lines.next() == Some("true"))
}

#[test]
fn the_profile_selects_folding_and_stripping() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-link-profile"));
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("base/src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        SOURCE.replace("fn main() {", "fn main() {\n    base::touch();"),
    )
    .unwrap();
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/src/lib.rs"),
        "#[inline(never)] pub fn touch() { std::hint::black_box(1); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='base'\nversion='0.1.0'\n\
         [[package]]\nname='link-profile'\nversion='0.1.0'\ndependencies=['base']\n",
    )
    .unwrap();
    let debug = root.join("target/flux/debug/link-profile");
    let release = root.join("target/flux/release/link-profile");

    build(root, "", &[]);
    let (symbols, folded) = inspect(&debug);
    assert!(symbols > 0 && !folded, "{symbols} {folded}");
    build(root, "[profile.dev]\nstrip=true\n", &[]);
    assert_eq!(inspect(&debug), (0, false));

    build(root, "", &["--release"]);
    assert_eq!(inspect(&release), (0, true));
    // Only the executable depends on the setting.
    let stderr = build(root, "[profile.release]\nstrip='none'\n", &["--release"]);
    assert!(stderr.contains("Fresh base"), "{stderr}");
    assert!(stderr.contains("Compiling link_profile"), "{stderr}");
    let (symbols, folded) = inspect(&release);
    assert!(symbols > 0 && folded, "{symbols} {folded}");
    let stderr = build(root, "[profile.release]\nlto=true\n", &["--release"]);
    assert!(stderr.contains("Fresh base"), "{stderr}");
    assert!(stderr.contains("Compiling link_profile"), "{stderr}");
    inspect(&release);
}
