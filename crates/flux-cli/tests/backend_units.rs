//! Partitioned fast builds preserve the existing cross-object Rust ABI.
#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The units that the whole program at `executable` lists in the store of its
/// directory. Each is the hash that names the unit's object.
fn listed_units(executable: &Path) -> BTreeSet<[u8; 32]> {
    let name = executable.file_name().unwrap().to_str().unwrap();
    let list = executable.with_file_name(format!(".backend-units/{name}.units"));
    let bytes = std::fs::read(list).unwrap();
    let (units, rest) = bytes.as_chunks::<32>();
    assert!(rest.is_empty());
    units.iter().copied().collect()
}

/// The objects in the store of `directory`.
fn stored_objects(directory: &Path) -> Vec<PathBuf> {
    (std::fs::read_dir(directory.join(".backend-units")).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some("o".as_ref()))
        .collect()
}

#[test]
fn partitioned_aggregate_calls_data_vtables_and_drop_match_rustc() {
    compare_partitioned_with_rustc(include_str!("../../../tests/run/backend_partition_abi.rs"));
}

#[test]
fn partitioned_private_constant_graphs_match_rustc() {
    compare_partitioned_with_rustc(include_str!("../../../tests/run/private_constants.rs"));
}

fn compare_partitioned_with_rustc(text: &str) {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-backend-units"));
    let root = scratch.path();
    let source = root.join("main.rs");
    std::fs::write(&source, text).unwrap();
    let reference = root.join("reference");
    let output = Command::new("rustc")
        .arg(&source)
        .args(["--edition=2024", "-O", "-o"])
        .arg(&reference)
        .output()
        .unwrap();
    support::oracle::success(&output, "rustc");
    let expected = Command::new(&reference).output().unwrap();
    support::oracle::success(&expected, "reference");
    for units in [1, 4, 8] {
        let executable = root.join(format!("units-{units}"));
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .arg("build")
                .arg(&source)
                .args(["--fast-build", "-o"])
                .arg(&executable)
                .env("FLUX_BACKEND_UNITS", units.to_string()),
            root,
            "compile",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "partitioned compiler");
        if units > 1 {
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("backend units: {units}, workers: 1"))
            );
        }
        let actual = Command::new(&executable).output().unwrap();
        assert_eq!(actual.status.code(), expected.status.code());
        assert_eq!(actual.stdout, expected.stdout);
        assert_eq!(actual.stderr, expected.stderr);
    }
}

#[test]
fn native_graph_reserves_root_budget_and_invalidates_unit_policy() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-backend-unit-budget"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='unit-budget'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='unit-budget'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        include_str!("../../../tests/run/backend_partition_abi.rs"),
    )
    .unwrap();
    for (units, fresh) in [(8, false), (8, true), (4, false), (4, true)] {
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--fast-build",
                    "-j2",
                    "--manifest-path",
                ])
                .arg(root.join("Cargo.toml"))
                .env("FLUX_BACKEND_UNITS", units.to_string()),
            root,
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "native graph");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if fresh {
            assert!(stderr.contains("Fresh unit_budget"), "{stderr}");
        } else {
            assert!(
                stderr.contains(&format!("backend units: {units}, workers: 2")),
                "{stderr}"
            );
        }
        let actual = Command::new(root.join("target/flux/fast/unit-budget"))
            .output()
            .unwrap();
        support::oracle::success(&actual, "partitioned executable");
        assert_eq!(actual.stdout, b"partitioned 108 243 42 42\ndropped\n");
    }
}

#[test]
fn persistent_units_reuse_unchanged_code_and_reject_corrupt_objects() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-backend-unit-cache"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='unit-cache'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='unit-cache'\nversion='0.1.0'\n",
    )
    .unwrap();
    let build = |source: &str, expected: &[u8]| {
        std::fs::write(root.join("src/main.rs"), source).unwrap();
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--fast-build",
                    "-j2",
                    "--manifest-path",
                ])
                .arg(root.join("Cargo.toml"))
                .env("FLUX_BACKEND_UNITS", "8")
                .env("FLUX_BACKEND_CACHE", "1"),
            root,
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "cached units");
        let actual = Command::new(root.join("target/flux/fast/unit-cache"))
            .output()
            .unwrap();
        support::oracle::success(&actual, "cached executable");
        assert_eq!(actual.stdout, expected);
        String::from_utf8(output.stderr).unwrap()
    };
    let source = "fn helper()->i32{7} fn main(){println!(\"{}\",helper());}\n";
    let first = build(source, b"7\n");
    assert!(first.contains("backend units reused: 0/8"), "{first}");
    // A physical edit forces the driver past executable freshness. Unit reuse
    // must survive the source revision and arena identity changes.
    let second = build(&format!("{source}// physical edit\n"), b"7\n");
    let hits = second
        .lines()
        .find_map(|line| line.strip_prefix("backend units reused: "))
        .unwrap();
    assert!(
        hits.split('/').next().unwrap().parse::<usize>().unwrap() > 0,
        "{second}"
    );
    std::fs::write(
        root.join("target/flux/fast/unit-cache.backend-units/unit-0.o"),
        b"corrupt",
    )
    .unwrap();
    let third = build(&format!("{source}// another physical edit\n"), b"7\n");
    assert!(!third.contains("backend units reused: 8/8"), "{third}");
    let changed = source.replace("{7}", "{19}");
    let fourth = build(&changed, b"19\n");
    assert!(!fourth.contains("backend units reused: 8/8"), "{fourth}");
}

/// Small programs have units without functions, which all have one key.
#[test]
fn first_builds_reuse_no_unit() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-empty-units"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    let manifest = "[package]\nname='empty-units'\nversion='0.1.0'\nedition='2024'\n";
    std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let lock = "version=4\n[[package]]\nname='empty-units'\nversion='0.1.0'\n";
    std::fs::write(root.join("Cargo.lock"), lock).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"{}\", 1); }\n",
    )
    .unwrap();
    let output = support::process::run(
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["build", "--offline", "--release", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .env("FLUX_BACKEND_UNITS", "256"),
        root,
        "build",
        Duration::from_secs(120),
    )
    .completed();
    support::oracle::success(&output, "empty units");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("units reused"), "{stderr}");
    let actual = Command::new(root.join("target/flux/release/empty-units"))
        .output()
        .unwrap();
    assert_eq!(actual.stdout, b"1\n");
}

#[test]
fn private_literal_edits_replace_only_the_consuming_cached_unit() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-private-literal"));
    let root = scratch.path();
    let source = root.join("main.rs");
    let executable = root.join("program");
    for (index, value) in ["first", "other", "first"].iter().enumerate() {
        std::fs::write(&source, format!("fn main() {{ println!(\"{value}\"); }}\n")).unwrap();
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_fluxc"))
                .arg("build")
                .arg(&source)
                .args(["--fast-build", "-o"])
                .arg(&executable)
                .env("FLUX_BACKEND_UNITS", "8")
                .env("FLUX_BACKEND_CACHE", "1"),
            root,
            "compile",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "literal edit");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let expected = if index == 0 { "0/8" } else { "7/8" };
        assert!(
            stderr.contains(&format!("backend units reused: {expected}")),
            "{stderr}"
        );
        let actual = Command::new(&executable).output().unwrap();
        support::oracle::success(&actual, "literal executable");
        assert_eq!(actual.stdout, format!("{value}\n").as_bytes());
        // Each slot has one object and one record, including after undo.
        assert_eq!(
            std::fs::read_dir(root.join("program.backend-units"))
                .unwrap()
                .count(),
            16
        );
    }
}

#[test]
fn native_callback_objects_survive_archive_changes() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-unit-native-callback"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='unit-native'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='unit-native'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(root.join("build.rs"), "fn main(){println!(\"cargo:rustc-link-search=native={}\",std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());}").unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        r#"
#[link(name="callback",kind="static")]
unsafe extern "C" { fn native_value()->i32; }
fn private_part(value:(i32,i32))->i32 { value.0 + value.1 }
#[unsafe(no_mangle)]
pub extern "C" fn rust_part()->i32 { private_part((3,4)) }
fn main(){
    // SAFETY: the fixture archive defines this function with the C ABI.
    println!("{}", unsafe { native_value() });
}
"#,
    )
    .unwrap();
    for value in [5, 9] {
        std::fs::write(root.join("callback.c"), format!("extern int rust_part(void); int native_value(void) {{ return {value} + rust_part(); }}")).unwrap();
        for (tool, args) in [
            ("cc", vec!["-c", "callback.c", "-o", "callback.o"]),
            ("ar", vec!["crs", "libcallback.a", "callback.o"]),
        ] {
            let output = Command::new(tool)
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            support::oracle::success(&output, tool);
        }
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--fast-build",
                    "-j2",
                    "--manifest-path",
                ])
                .arg(root.join("Cargo.toml"))
                .env("FLUX_BACKEND_UNITS", "8")
                .env("FLUX_BACKEND_CACHE", "1"),
            root,
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "native callback build");
        if value == 9 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("backend units reused: 8/8"), "{stderr}");
        }
        let actual = Command::new(root.join("target/flux/fast/unit-native"))
            .output()
            .unwrap();
        support::oracle::success(&actual, "native callback");
        assert_eq!(actual.stdout, format!("{}\n", value + 7).as_bytes());
    }
}

/// Native link requests select whole-program lowering, which then splits.
#[test]
fn optimized_whole_programs_split_and_match_rustc() {
    optimized_whole_programs("flux-unit-whole-program", None);
}

/// A unit over the value limit splits again, and the parts link together.
#[test]
fn overloaded_units_of_optimized_whole_programs_split_and_match_rustc() {
    optimized_whole_programs("flux-unit-whole-program-parts", Some("200"));
}

fn optimized_whole_programs(directory: &str, unit_values: Option<&str>) {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join(directory));
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src/bin")).unwrap();
    // flux unwinds only on macOS.
    let panic = if cfg!(target_os = "macos") {
        "unwind"
    } else {
        "abort"
    };
    std::fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname='unit-program'\nversion='0.1.0'\nedition='2024'\n[profile.release]\npanic='{panic}'\n"),
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='unit-program'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("build.rs"),
        "fn main(){println!(\"cargo:rustc-link-search=native={}\",std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());}",
    )
    .unwrap();
    // The edit only changes a value. With another function, one of these few
    // units can pass twice its share and give functions to all the others.
    let abi = include_str!("../../../tests/run/backend_partition_abi.rs");
    let editable = format!("{abi}\nfn edited() -> i32 {{ 7 }}\n").replacen(
        "fn main() {",
        "fn main() { assert!(std::hint::black_box(edited()) > 5);",
        1,
    );
    assert!(editable.contains("black_box(edited())"));
    let programs = [
        ("abi", editable.as_str()),
        (
            "constants",
            include_str!("../../../tests/run/private_constants.rs"),
        ),
        (
            "threads",
            include_str!("../../../tests/run/thread_local.rs"),
        ),
        (
            "unwind",
            include_str!("../../../tests/run/panic_payload_text.rs"),
        ),
    ];
    for (name, text) in programs {
        std::fs::write(root.join(format!("src/bin/{name}.rs")), text).unwrap();
    }
    let build = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-O", "-j2", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .env("FLUX_BACKEND_UNITS", "8")
            .env_remove("FLUX_BACKEND_UNIT_VALUES");
        if let Some(limit) = unit_values {
            command.env("FLUX_BACKEND_UNIT_VALUES", limit);
        }
        let output = support::process::run(&mut command, root, "build", Duration::from_secs(300))
            .completed();
        support::oracle::success(&output, "whole programs in units");
        String::from_utf8(output.stderr).unwrap()
    };
    build();
    for (name, _) in programs {
        let reference = root.join(format!("{name}-reference"));
        let output = Command::new("rustc")
            .arg(root.join(format!("src/bin/{name}.rs")))
            .args(["--edition=2024", "-O", &format!("-Cpanic={panic}"), "-o"])
            .arg(&reference)
            .output()
            .unwrap();
        support::oracle::success(&output, "rustc");
        let expected = Command::new(&reference).output().unwrap();
        let executable = root.join("target/flux/release").join(name);
        let actual = Command::new(&executable).output().unwrap();
        assert_eq!(actual.status.code(), expected.status.code(), "{name}");
        assert_eq!(actual.stdout, expected.stdout, "{name}");
        // Eight units, at most eight for the functions of the program's own
        // crate and as many for its instances, and the parts of those over
        // the limit.
        let units = listed_units(&executable).len();
        if unit_values.is_some() {
            assert!(units > 24, "{name}: {units}");
        } else {
            assert!((9..=24).contains(&units), "{name}: {units}");
        }
    }
    let (name, _) = programs[0];
    let source = root.join(format!("src/bin/{name}.rs"));
    let edited = std::fs::read_to_string(&source).unwrap();
    assert!(edited.contains("{ 7 }"));
    std::fs::write(source, edited.replace("{ 7 }", "{ 9 }")).unwrap();
    let stderr = build();
    let reused: usize = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("backend units reused: ")?
                .split('/')
                .next()
        })
        .unwrap_or_else(|| panic!("{stderr}"))
        .parse()
        .unwrap();
    assert!(reused >= 4, "{stderr}");
    let units: usize = stderr
        .lines()
        .find_map(|line| {
            let counts = line.strip_prefix("backend units reused: ")?;
            counts.split_once('/')?.1.split(',').next()
        })
        .unwrap_or_else(|| panic!("{stderr}"))
        .parse()
        .unwrap();
    assert!(reused < units, "{stderr}");
    assert_eq!(units > 24, unit_values.is_some(), "{stderr}");
}

/// A whole program in units keeps a summary of each lowered instance. After
/// a body edit in a dependency, a build lowers that crate's functions and
/// the definitions of the units that compile, and its executable is the one
/// that lowering every instance builds. Items that the edit adds or removes
/// do not matter to the others, and those that it changes only matter to what
/// names their crate or one that depends on it.
#[test]
fn whole_programs_lower_only_what_an_edit_reaches() {
    edits_of_a_whole_program("flux-lowering-summaries", false);
}

/// The same when a dependency's bodies are decoded on first use: the build
/// decodes those it lowers without having scanned them.
#[test]
fn whole_programs_lower_dependencies_that_no_scan_has_read() {
    edits_of_a_whole_program("flux-lowering-summaries-deferred", true);
}

fn edits_of_a_whole_program(directory: &str, deferred: bool) {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join(directory));
    let root = scratch.path();
    for directory in ["src", "base/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbase={path='base'}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n\
         [[package]]\nname='base'\nversion='0.1.0'\n",
    )
    .unwrap();
    // A native link request selects whole-program lowering.
    std::fs::write(
        root.join("build.rs"),
        "fn main(){println!(\"cargo:rustc-link-search=native={}\",std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());}",
    )
    .unwrap();
    const MAIN: &str = "fn main() {\n\
         println!(\"{} {} {}\", base::value(), base::generic(5u8), base::text());\n\
         assert_eq!(base::limit(), base::LIMITS[0]);\n}\n";
    std::fs::write(root.join("src/main.rs"), MAIN).unwrap();
    let write_base = |value: &str, text: &str, limit: u32| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!(
                "pub fn value() -> u32 {{ {value} }}\n\
                 pub fn text() -> &'static str {{ \"{text}\" }}\n\
                 pub fn add_one(x: u32) -> u32 {{ x + 1 }}\n\
                 pub static LIMITS: [u32; 2] = [{limit}, 2];\n\
                 pub fn limit() -> u32 {{ LIMITS.iter().copied().max().unwrap() }}\n\
                 pub fn generic<T: Into<u32>>(x: T) -> u32 {{ x.into() + 10 }}\n\
                 pub fn tracked(x: &[u32]) -> Option<u32> {{ x.iter().map(|x| x + 1).max() }}\n"
            ),
        )
        .unwrap();
    };
    let base = |value: &str, text: &str| write_base(value, text, 9);
    let executable = root.join("target/flux/debug/app");
    let summaries = executable.with_extension("lowering-summaries");
    // How many of all instances a line of the build's messages counts.
    let counts = |messages: &str, prefix: &str| {
        let line = messages
            .lines()
            .find_map(|line| line.strip_prefix(prefix))?;
        let (count, total) = line.trim_end_matches(" instances").split_once('/')?;
        Some((
            count.parse::<usize>().unwrap(),
            total.parse::<usize>().unwrap(),
        ))
    };
    // Builds, runs the program, and returns the build's messages and how
    // many instances kept their summaries.
    let build = |mode: Option<&str>, expected: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j2", "--timings", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .env("FLUX_BACKEND_UNITS", "4")
            .env("FLUX_DAEMON", "0")
            .env_remove("FLUX_LOWERING_SUMMARIES")
            .env_remove("FLUX_DEFER_DEPENDENCY_MIR");
        if let Some(mode) = mode {
            command.env("FLUX_LOWERING_SUMMARIES", mode);
        }
        if deferred {
            command.env("FLUX_DEFER_DEPENDENCY_MIR", "1");
        }
        let output = support::process::run(&mut command, root, "build", Duration::from_secs(300))
            .completed();
        support::oracle::success(&output, "whole program with summaries");
        let actual = Command::new(&executable).output().unwrap();
        support::oracle::success(&actual, "app");
        assert_eq!(String::from_utf8_lossy(&actual.stdout), expected);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let app = stderr.rsplit("Compiling app").next().unwrap();
        let reused = counts(app, "lowering reused ");
        (app.to_owned(), reused)
    };
    // Lowers every instance of the same sources and compares the result.
    let matches_full_lowering = |expected: &str| {
        let lazy = std::fs::read(&executable).unwrap();
        std::fs::remove_file(&summaries).unwrap();
        let mut record = executable.clone().into_os_string();
        record.push(".fresh.json");
        std::fs::remove_file(record).unwrap();
        let (stderr, reused) = build(None, expected);
        assert_eq!(reused.unwrap().0, 0, "{stderr}");
        let units = stderr
            .lines()
            .find_map(|line| line.strip_prefix("backend units reused: "))
            .unwrap_or_else(|| panic!("{stderr}"));
        let (reused, total) = units[..units.find(',').unwrap()].split_once('/').unwrap();
        assert_eq!(reused, total, "{stderr}");
        assert!(
            lazy == std::fs::read(&executable).unwrap(),
            "lowering every instance built another executable"
        );
    };

    base("add_one(0)", "one");
    let (stderr, reused) = build(None, "1 15 one\n");
    assert_eq!(reused.unwrap().0, 0, "{stderr}");
    assert!(summaries.is_file());

    base("add_one(2)", "one");
    let (stderr, reused) = build(None, "3 15 one\n");
    let (reused, total) = reused.unwrap();
    assert!(0 < reused && reused < total, "{stderr}");
    assert!(stderr.contains(" summarized definitions"), "{stderr}");
    let (scanned, total) = counts(&stderr, "mono collection scanned ").unwrap();
    assert!(0 < scanned && scanned < total / 4, "{stderr}");
    matches_full_lowering("3 15 one\n");

    // A new instance and a new constant. `verify` lowers every summarized
    // definition and compares it with its summary.
    base("generic(7u16) + add_one(2)", "two words");
    let (stderr, reused) = build(Some("verify"), "20 15 two words\n");
    assert!(reused.unwrap().0 > 0, "{stderr}");
    assert!(!stderr.contains("out of date"), "{stderr}");
    matches_full_lowering("20 15 two words\n");

    // The program no longer reaches the new instance, then reaches it again.
    for (value, expected) in [
        ("add_one(5)", "6 15 two words\n"),
        ("add_one(5) + generic(1u16)", "17 15 two words\n"),
    ] {
        base(value, "two words");
        let (stderr, reused) = build(Some("verify"), expected);
        assert!(reused.unwrap().0 > 0, "{stderr}");
        matches_full_lowering(expected);
    }

    // Other crates can evaluate a static, so its value is in the interface.
    write_base("add_one(5)", "two words", 8);
    let (stderr, reused) = build(Some("verify"), "6 15 two words\n");
    let (reused, total) = reused.unwrap();
    assert!(total / 2 < reused && reused < total, "{stderr}");
    matches_full_lowering("6 15 two words\n");

    // Closures, also ones that take the numbers of others, the lines of what
    // follows them, and functions that become reified or are no longer.
    for (value, expected) in [
        ("(|x| add_one(x))(6)", "7 15 two words\n"),
        (
            "[1, 2].iter().map(|x| add_one(*x)).sum()",
            "5 15 two words\n",
        ),
        (
            "let n = 2;\n let twice = move |x: u32| x * n;\n\n\
             [1, 2].iter().map(|x| add_one(twice(*x))).sum()",
            "8 15 two words\n",
        ),
        (
            "let f: fn(u32) -> u32 = add_one;\n std::hint::black_box(f)(7)",
            "8 15 two words\n",
        ),
        (
            "let f: &dyn Fn(u32) -> u32 = &|x| add_one(x);\n f(8)",
            "9 15 two words\n",
        ),
        ("\n\n add_one(9)", "10 15 two words\n"),
    ] {
        write_base(value, "two words", 8);
        let (stderr, reused) = build(Some("verify"), expected);
        let (reused, total) = reused.unwrap();
        assert!(total / 2 < reused && reused < total, "{stderr}");
        assert!(!stderr.contains("out of date"), "{stderr}");
        matches_full_lowering(expected);
    }

    // Items that come and go in front of the others, whose numbers they move.
    let write_items = |items: &str, value: &str| {
        write_base(value, "two words", 8);
        let library = root.join("base/src/lib.rs");
        let others = std::fs::read_to_string(&library).unwrap();
        std::fs::write(
            library,
            format!("{items}pub struct Old(pub u32);\n{others}"),
        )
        .unwrap();
    };
    const PRIVATE: &str = "fn new(x: u32) -> u32 { x * 2 }\n";
    const PUBLIC: &str = "pub mod new { pub const ONES: [u32; 1 + 2] = [1; 3];\n\
         pub fn sum<T: Copy + Into<u32>>(x: &[T]) -> u32 { x.iter().map(|&x| x.into()).sum() } }\n";
    const TYPE: &str = "#[derive(Debug, Clone, PartialEq)]\nstruct Loud { x: u32, y: Vec<Old> }\n\
         impl Clone for Old { fn clone(&self) -> Self { Old(self.0) } }\n";
    const OLD: &str = "#[derive(Debug, PartialEq)]\n";
    const LOUD: &str = "#[derive(Debug, Clone, PartialEq)]\nstruct Loud { x: u32, y: Vec<u8> }\n\
         impl Drop for Loud { fn drop(&mut self) { self.y.push(1); } }\n\
         impl From<Loud> for u32 { fn from(loud: Loud) -> u32 { loud.x } }\n\
         trait Speak { fn speak(&self) -> u32; }\n\
         impl Speak for u32 { fn speak(&self) -> u32 { *self } }\n";
    const SPEAK: &str = "{ let loud = Loud { x: 3, y: vec![2] };\n\
         let text = format!(\"{:?}\", loud.clone());\n\
         assert_eq!(text, \"Loud { x: 3, y: [2] }\");\n\
         let speak: &dyn Speak = &4u32;\n\
         u32::from(loud) + speak.speak() }";
    write_items("", "add_one(9)");
    build(None, "10 15 two words\n");
    for (items, value, expected) in [
        (PRIVATE.to_owned(), "add_one(9)", "10 15 two words\n"),
        (PRIVATE.to_owned(), "new(9)", "18 15 two words\n"),
        (
            format!("{PUBLIC}{PRIVATE}"),
            "new(9) + new::ONES[2] + new::sum(&[1u8, 2])",
            "22 15 two words\n",
        ),
        (
            format!("{LOUD}{PUBLIC}"),
            "new::sum(&[1u8, 2])",
            "3 15 two words\n",
        ),
        (format!("{LOUD}{PUBLIC}"), SPEAK, "7 15 two words\n"),
        (PRIVATE.to_owned(), "new(1)", "2 15 two words\n"),
        // The new blocks are for a type that the others can use already.
        (format!("{TYPE}{OLD}"), "add_one(1)", "2 15 two words\n"),
        // A function that code can have called has another signature.
        (
            format!("{PRIVATE}{TYPE}{OLD}"),
            "new(2)",
            "4 15 two words\n",
        ),
        (
            format!("fn new(x: u32) -> u64 {{ u64::from(x) }}\n{TYPE}{OLD}"),
            "new(2) as u32",
            "2 15 two words\n",
        ),
        (String::new(), "add_one(9)", "10 15 two words\n"),
    ] {
        write_items(&items, value);
        let (stderr, reused) = build(Some("verify"), expected);
        let (reused, total) = reused.unwrap();
        assert!(
            total / 2 < reused && reused < total,
            "{items}{value}\n{stderr}"
        );
        assert!(!stderr.contains("out of date"), "{stderr}");
        matches_full_lowering(expected);
    }

    // Items that the unedited program uses: the layout of a type, a method
    // table, a constant and a destructor.
    const USER: &str = "fn main() {\n\
         let shapes = vec![base::Shape::new(3); base::COUNT];\n\
         let areas: Vec<Box<dyn base::Area>> = vec![Box::new(shapes[0].clone())];\n\
         println!(\"{} {} {}\", size_of_val(&shapes[..]), areas[0].area(), shapes.len());\n}\n";
    const SHAPE: &str = "#[derive(Clone)] pub struct Shape { side: u8 }\n\
         impl Shape { pub fn new(side: u8) -> Self { Self { side } } }\n\
         pub const fn count() -> usize { 2 }\n\
         pub const COUNT: usize = count();\n\
         pub trait Area { fn area(&self) -> u32; }\n\
         impl Area for Shape { fn area(&self) -> u32 { self.side as u32 * 2 } }\n";
    std::fs::write(root.join("src/main.rs"), USER).unwrap();
    let mut shape = SHAPE.to_owned();
    write_items(&shape, "add_one(9)");
    build(None, "2 6 2\n");
    for (from, to, expected) in [
        ("{ side: u8 }", "{ side: u8, wide: u64 }", "32 6 2\n"),
        ("{ 2 }", "{ 3 }", "48 6 3\n"),
        (
            "trait Area { ",
            "trait Area { fn name(&self) -> u32 { 1 } ",
            "48 6 3\n",
        ),
        (
            "impl Area",
            "impl Drop for Shape { fn drop(&mut self) { print!(\"x\"); } }\nimpl Area",
            "48 6 3\nxxxx",
        ),
        ("{ print!(\"x\"); }", "{ print!(\"y\"); }", "48 6 3\nyyyy"),
        (
            "impl Drop for Shape { fn drop(&mut self) { print!(\"y\"); } }",
            "",
            "48 6 3\n",
        ),
    ] {
        assert!(shape.contains(from), "{from}");
        shape = shape
            .replacen(from, to, 1)
            .replace("Self { side }", "Self { side, wide: 1 }");
        write_items(&shape, "add_one(9)");
        let (stderr, reused) = build(Some("verify"), expected);
        let (reused, total) = reused.unwrap();
        assert!(total / 2 < reused && reused < total, "{to}\n{stderr}");
        assert!(!stderr.contains("out of date"), "{stderr}");
        matches_full_lowering(expected);
    }
    std::fs::write(root.join("src/main.rs"), MAIN).unwrap();
    write_items("", "add_one(9)");
    build(None, "10 15 two words\n");

    // The program's own crate is like any other.
    std::fs::write(
        root.join("src/main.rs"),
        MAIN.replace(
            "base::value()",
            "\n[base::value()].iter().map(|x| x + 1).max().unwrap()",
        ),
    )
    .unwrap();
    let (stderr, reused) = build(Some("verify"), "11 15 two words\n");
    let (reused, total) = reused.unwrap();
    assert!(total / 2 < reused && reused < total, "{stderr}");
    matches_full_lowering("11 15 two words\n");
    std::fs::write(root.join("src/main.rs"), MAIN).unwrap();

    // Half a file is no summaries at all.
    let bytes = std::fs::read(&summaries).unwrap();
    std::fs::write(&summaries, &bytes[..bytes.len() / 2]).unwrap();
    base("add_one(3)", "two words");
    let (stderr, reused) = build(None, "4 15 two words\n");
    assert_eq!(reused.unwrap().0, 0, "{stderr}");

    base("add_one(4)", "two words");
    let (stderr, reused) = build(Some("0"), "5 15 two words\n");
    assert!(reused.is_none(), "{stderr}");
}

/// Builds `text` as a package split into eight units, then applies each edit
/// in turn. An edit names the text it replaces, the program's new output and
/// whether it reaches the pinned unit alone. `whole` links the package as one
/// program.
fn pinned_unit_survives_edits(
    name: &str,
    text: &str,
    expected: &str,
    edits: &[(&str, &str, &str, bool)],
    release: bool,
    whole: bool,
) {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join(format!(
        "flux-pinned-unit-{name}-{}-{}",
        if release { "release" } else { "debug" },
        if whole { "whole" } else { "executable" }
    )));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='pinned-unit'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='pinned-unit'\nversion='0.1.0'\n",
    )
    .unwrap();
    if whole {
        // A native link request selects whole-program lowering.
        std::fs::write(
            root.join("build.rs"),
            "fn main(){println!(\"cargo:rustc-link-search=native={}\",std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());}",
        )
        .unwrap();
    }
    let profile = if release { "release" } else { "debug" };
    let executable = root.join("target/flux").join(profile).join("pinned-unit");
    let build = |source: &str, expected: &str| {
        std::fs::write(root.join("src/main.rs"), source).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command.args(["build", "--offline", "-j2"]);
        if release {
            command.arg("--release");
        }
        let output = support::process::run(
            command
                .arg("--manifest-path")
                .arg(root.join("Cargo.toml"))
                .env("FLUX_BACKEND_UNITS", "8"),
            root,
            "build",
            Duration::from_secs(300),
        )
        .completed();
        support::oracle::success(&output, "program with a pinned unit");
        let actual = Command::new(&executable).output().unwrap();
        support::oracle::success(&actual, "executable with a pinned unit");
        assert_eq!(String::from_utf8_lossy(&actual.stdout), expected, "{name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        stderr
            .lines()
            .find_map(|line| line.strip_prefix("backend units reused: "))
            .map(|rest| rest[..rest.find(',').unwrap()].to_owned())
    };
    build(text, expected);
    // Eight requested units and the pinned one. An optimized whole program
    // also has units of its own crate.
    let units = if release || whole {
        listed_units(&executable).len()
    } else {
        // Each is an object and a record.
        let files = std::fs::read_dir(executable.with_extension("backend-units")).unwrap();
        files.count() / 2
    };
    if release {
        assert!((10..=25).contains(&units), "{name}: {units}");
    } else {
        assert_eq!(units, 9, "{name}");
    }
    let mut source = text.to_owned();
    for &(from, to, expected, pinned_only) in edits {
        assert!(source.contains(from), "{from}");
        source = source.replace(from, to);
        let reused = build(&source, expected).unwrap_or_else(|| panic!("{name}: {from}"));
        let (reused, total) = reused.split_once('/').unwrap();
        assert_eq!(total, units.to_string(), "{name}: {from}");
        let reused: usize = reused.parse().unwrap();
        if pinned_only {
            assert_eq!(reused, units - 1, "{name}: {from}");
        } else {
            assert!(
                (units - 4..units).contains(&reused),
                "{name}: {from}: {reused}"
            );
        }
    }
}

/// `global_asm!` and the definitions that naked functions name keep one
/// unit; an edit there rebuilds that unit, and an edit elsewhere reuses it.
#[test]
fn programs_with_assembly_split_and_rebuild_only_edited_units() {
    let text = include_str!("../../../tests/run/backend_partition_assembly.rs");
    let global = if cfg!(target_arch = "aarch64") {
        ("\"mov x0, #7\"", "\"mov x0, #9\"")
    } else {
        ("\"mov eax, 7\"", "\"mov eax, 9\"")
    };
    let mut edits = vec![
        ("**x > 2", "**x > 1", "7 82 60 3\n", false),
        (global.0, global.1, "9 82 60 3\n", true),
        // `double` is private and named by a naked function on arm64, so
        // its callers share the assembly's unit. Elsewhere it is ordinary.
        (
            "value * 2",
            "value * 3",
            "9 123 70 3\n",
            cfg!(target_arch = "aarch64"),
        ),
    ];
    if cfg!(target_arch = "aarch64") {
        edits.push(("add w0, w0, #1", "add w0, w0, #2", "9 126 70 3\n", true));
    }
    for (release, whole) in [(false, false), (true, false), (false, true), (true, true)] {
        pinned_unit_survives_edits("assembly", text, "7 82 60 2\n", &edits, release, whole);
    }
}

/// Definitions with an explicit section keep one unit and their order.
#[test]
fn programs_with_sections_split_and_rebuild_only_edited_units() {
    let text = include_str!("../../../tests/run/backend_partition_sections.rs");
    let edits = [
        ("**x > 2", "**x > 1", "12 17 22 3\n", false),
        ("value + 3", "value + 5", "12 17 30 3\n", true),
        ("RECORD: u32 = 17", "RECORD: u32 = 19", "12 19 30 3\n", true),
        // The initializers run in the order of the array.
        ("[first, second]", "[second, first]", "3 19 30 3\n", false),
    ];
    for (release, whole) in [(false, false), (true, false), (false, true), (true, true)] {
        pinned_unit_survives_edits("sections", text, "12 17 22 2\n", &edits, release, whole);
    }
}

#[test]
fn executable_units_keep_their_objects_across_edits_elsewhere() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-executable-units"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='exe-units'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='exe-units'\nversion='0.1.0'\n",
    )
    .unwrap();
    let build = |source: &str, expected: &[u8]| {
        std::fs::write(root.join("src/main.rs"), source).unwrap();
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args(["build", "--offline", "--release", "-j2", "--manifest-path"])
                .arg(root.join("Cargo.toml"))
                .env("FLUX_BACKEND_UNITS", "8"),
            root,
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "executable units");
        let actual = Command::new(root.join("target/flux/release/exe-units"))
            .output()
            .unwrap();
        support::oracle::success(&actual, "unit executable");
        assert_eq!(actual.stdout, expected);
        let stderr = String::from_utf8(output.stderr).unwrap();
        stderr
            .lines()
            .find_map(|line| line.strip_prefix("backend units reused: "))
            .map(|rest| rest[..rest.find(',').unwrap()].to_owned())
    };
    let source = "mod a { pub fn helper(v: &[u32]) -> u32 { v.iter().map(|x| x * 7).sum() } }\n\
                  mod b { pub fn other(v: &[u32]) -> usize { v.iter().filter(|x| **x > 2).count() } }\n\
                  fn main() { let v = vec![1, 2, 3, 4]; println!(\"{} {}\", a::helper(&v), b::other(&v)); }\n";
    build(source, b"70 2\n");
    // Symbols are named by the crate's identity, not its source, so a
    // comment changes no unit.
    let comment = build(&format!("{source}// comment\n"), b"70 2\n");
    let comment = comment.unwrap();
    let (reused, total) = comment.split_once('/').unwrap();
    assert_eq!(reused, total);
    let body = build(&source.replace("x * 7", "x * 9"), b"90 2\n").unwrap();
    let reused: usize = body.split('/').next().unwrap().parse().unwrap();
    assert!(reused >= 5, "{body}");
}

/// Executables of a package compile the units they have in common once, also
/// when they build at the same time, and an edit of one leaves the others'.
#[test]
fn executables_of_a_package_share_the_units_of_their_libraries() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-shared-units"));
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src/bin")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='shared-units'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='shared-units'\nversion='0.1.0'\n",
    )
    .unwrap();
    let library = "pub fn words(text: &str) -> Vec<String> { \
                       let mut words: Vec<_> = text.split(' ').map(str::to_owned).collect(); \
                       words.sort(); words }\n\
                   pub fn total(values: &[f64]) -> f64 { values.iter().map(|v| v * 2.0).sum() }\n\
                   #[track_caller] pub fn one(n: f64) -> f64 { assert!(n > 0.0); total(&[n]) }\n\
                   pub fn two(n: f64) -> f64 { one(n) + total(&[n]) }\n";
    std::fs::write(root.join("src/lib.rs"), library).unwrap();
    // Each has a type of its own, so some instances differ. The last one uses
    // less of the library, and only the others take the address of functions
    // that the library calls.
    let program = |word: &str, both: bool| {
        let total = match both {
            true => {
                "[shared_units::one, shared_units::two].map(|f: fn(f64) -> f64| f(1.0))[1] + 4.0"
            }
            false => "shared_units::two(0.125)",
        };
        format!(
            "#[derive(Debug, Clone, PartialEq)] struct Own(String);\n\
             fn main() {{ let own: Vec<Own> = shared_units::words(\"b a {word}\")\n\
                 .into_iter().map(Own).collect();\n\
                 println!(\"{{own:?}} {{}}\", {total}); }}\n"
        )
    };
    let names = ["first", "second", "third"];
    let source = |name: &str| root.join(format!("src/bin/{name}.rs"));
    for name in names {
        std::fs::write(source(name), program(name, name != "third")).unwrap();
    }
    let release = root.join("target/flux/release");
    let run = |name: &str| {
        let output = Command::new(release.join(name)).output().unwrap();
        support::oracle::success(&output, name);
        String::from_utf8(output.stdout).unwrap()
    };
    let lowering = std::cell::Cell::new("verify");
    let run_build = |arguments: &[&str]| {
        support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args(["build", "--offline", "--release", "--manifest-path"])
                .arg(root.join("Cargo.toml"))
                .args(arguments)
                .env("FLUX_BACKEND_UNITS", "16")
                // What one executable lowers for the others, they check.
                .env("FLUX_SHARED_LOWERING", lowering.get()),
            root,
            "build",
            Duration::from_secs(300),
        )
        .completed()
    };
    let build = |arguments: &[&str]| {
        let output = run_build(arguments);
        support::oracle::success(&output, "executables that share units");
        String::from_utf8(output.stderr).unwrap()
    };
    let stored = || {
        let lists = names.map(|name| listed_units(&release.join(name)));
        let all: BTreeSet<_> = lists.iter().flatten().copied().collect();
        assert_eq!(stored_objects(&release).len(), all.len());
        lists
    };
    // Six jobs build two executables beside each other.
    build(&["-j6"]);
    for name in names {
        let total = if name == "third" { "0.5" } else { "8" };
        let expected = format!("[Own(\"a\"), Own(\"b\"), Own(\"{name}\")] {total}\n");
        assert_eq!(run(name), expected);
    }
    let first = stored();
    let shared = first[0].intersection(&first[1]).count();
    assert!(shared >= 12, "{shared} of {}", first[0].len());
    assert!(first[0] != first[1]);
    // Every executable gets the same units if it copies what another one
    // lowered, and if it compiles alone.
    lowering.set("1");
    std::fs::remove_dir_all(&release).unwrap();
    build(&["-j6"]);
    assert_eq!(stored(), first);
    std::fs::remove_dir_all(&release).unwrap();
    for name in ["third", "second", "first"] {
        let log = build(&["-j1", "--bin", name]);
        assert!(log.contains(&format!("Compiling {name}")), "{log}");
    }
    assert_eq!(stored(), first);

    // The edit of one executable replaces its units only.
    let text = program("edited", true);
    std::fs::write(source("second"), &text).unwrap();
    build(&["-j6"]);
    assert_eq!(
        run("second"),
        "[Own(\"a\"), Own(\"b\"), Own(\"edited\")] 8\n"
    );
    let edited = stored();
    assert_eq!((&edited[0], &edited[2]), (&first[0], &first[2]));
    assert!(edited[1] != first[1]);

    // A damaged object compiles again.
    for object in stored_objects(&release) {
        let mut bytes = std::fs::read(&object).unwrap();
        bytes[8] ^= 0x55;
        std::fs::write(object, bytes).unwrap();
    }
    std::fs::write(source("second"), text.replace("edited", "final")).unwrap();
    build(&["-j6"]);
    assert_eq!(
        run("second"),
        "[Own(\"a\"), Own(\"b\"), Own(\"final\")] 8\n"
    );

    // Executables do not wait for ever for a library that does not compile,
    // and an error in any of them fails the build.
    let path = root.join("src/lib.rs");
    for (path, text) in [
        (path.clone(), library.to_owned()),
        (source("first"), program("first", true)),
        (source("third"), program("third", false)),
    ] {
        std::fs::write(
            &path,
            text.replace("let mut", "let")
                .replace("let own:", "let own: &"),
        )
        .unwrap();
        let output = run_build(&["-j6"]);
        assert!(!output.status.success(), "{}", path.display());
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("error"), "{log}");
        std::fs::write(&path, text).unwrap();
        build(&["-j6"]);
        assert_eq!(run("first"), "[Own(\"a\"), Own(\"b\"), Own(\"first\")] 8\n");
    }
    // An edit of the library reaches all of them.
    std::fs::write(&path, library.replace("v * 2.0", "v * 4.0")).unwrap();
    build(&["-j6"]);
    for (name, total) in [("first", "12"), ("second", "12"), ("third", "1")] {
        assert!(run(name).ends_with(&format!("] {total}\n")), "{name}");
    }
    stored();
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn small_debug_jit_executables_use_four_units_and_respect_the_profile() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-small-jit"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    let source = root.join("src/main.rs");
    std::fs::write(
        &source,
        include_str!("../../../examples/programs/round2/hashmap.rs"),
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='small-jit'\nversion='0.1.0'\n",
    )
    .unwrap();
    let reference = root.join("reference");
    let built = Command::new("rustc")
        .args(["--edition=2024", "-C", "panic=abort", "-o"])
        .arg(&reference)
        .arg(&source)
        .output()
        .unwrap();
    support::oracle::success(&built, "rustc");
    let reference = Command::new(reference).output().unwrap();
    support::oracle::success(&reference, "reference");

    for (profile, split) in [("", true), ("codegen-units=1\n", false)] {
        std::fs::write(
            root.join("Cargo.toml"),
            format!("[package]\nname='small-jit'\nversion='0.1.0'\nedition='2024'\n[profile.dev]\npanic='abort'\n{profile}"),
        )
        .unwrap();
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args(["build", "--offline", "--jit", "--timings", "-j4"])
                .current_dir(root)
                .env_remove("FLUX_BACKEND_UNITS")
                .env("FLUX_DAEMON", "0")
                .env("FLUX_EXPERIMENT_PARALLEL_LINKED_MONO", "1")
                .env("FLUX_EXPERIMENT_SMALL_EXECUTABLE_UNITS", "1"),
            root,
            "build-small-jit",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "small JIT build");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("Compiling "), "{stderr}");
        assert!(stderr.contains("  mono collection"), "{stderr}");
        assert!(
            stderr.contains("linked monomorphization worker budget: 4"),
            "{stderr}"
        );
        assert_eq!(stderr.contains("backend units reused"), split, "{stderr}");
        if split {
            assert!(stderr.contains("backend units reused: 0/4"), "{stderr}");
        }
        let actual = Command::new(root.join("target/flux/debug/small-jit"))
            .output()
            .unwrap();
        assert_eq!(actual.status.code(), reference.status.code());
        assert_eq!(actual.stdout, reference.stdout);
        assert_eq!(actual.stderr, reference.stderr);
    }
}

#[test]
fn split_libraries_publish_metadata_early_and_link_every_unit() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-library-units"));
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("helper/src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nhelper={path='helper'}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("helper/Cargo.toml"),
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("helper/src/lib.rs"),
        "pub mod a {\n\
             pub fn sum(v: &[u32]) -> u32 { bias(v.iter().map(|x| x * 3).sum()) }\n\
             fn bias(n: u32) -> u32 { n + 0 }\n\
         }\n\
         pub mod b { pub fn above<T: PartialOrd>(v: &[T], t: T) -> usize { v.iter().filter(|x| **x > t).count() } }\n\
         pub mod c {\n\
             pub struct Names(pub Vec<String>);\n\
             impl Drop for Names { fn drop(&mut self) { println!(\"dropped {}\", self.0.len()); } }\n\
             pub fn names(n: usize) -> Names { Names((0..n).map(|i| format!(\"n{i}\")).collect()) }\n\
         }\n\
         pub mod d { pub trait Shape { fn area(&self) -> u32; } pub struct Sq(pub u32);\n\
             impl Shape for Sq { fn area(&self) -> u32 { self.0 * self.0 } }\n\
             pub fn total(shapes: &[Box<dyn Shape>]) -> u32 { shapes.iter().map(|s| s.area()).sum() } }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "use helper::d::Shape;\n\
         fn main() {\n\
             let v = vec![1, 2, 3, 4];\n\
             let shapes: Vec<Box<dyn Shape>> = vec![Box::new(helper::d::Sq(3)), Box::new(helper::d::Sq(4))];\n\
             let names = helper::c::names(3);\n\
             println!(\"{} {} {} {}\", helper::a::sum(&v), helper::b::above(&v, 2), helper::d::total(&shapes), names.0.join(\",\"));\n\
         }\n",
    )
    .unwrap();
    // `cutoff` links the objects of the libraries, as debug builds do. A
    // release build otherwise compiles the program from their MIR.
    let release = |mode: Option<&str>, units: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args([
                "build",
                "--offline",
                "--release",
                "--timings",
                "-j4",
                "--manifest-path",
            ])
            .arg(root.join("Cargo.toml"))
            .env_remove("FLUX_EXPERIMENTAL_NATIVE_LINK")
            .env_remove("FLUX_BACKEND_UNITS");
        if let Some(mode) = mode {
            command.env("FLUX_EXPERIMENTAL_NATIVE_LINK", mode);
        }
        if let Some(units) = units {
            command.env("FLUX_BACKEND_UNITS", units);
        }
        let output = support::process::run(&mut command, root, "build", Duration::from_secs(120))
            .completed();
        support::oracle::success(&output, "release build");
        let actual = Command::new(root.join("target/flux/release/app"))
            .output()
            .unwrap();
        support::oracle::success(&actual, "release executable");
        assert_eq!(actual.stdout, b"30 2 25 n0,n1,n2\ndropped 3\n", "{mode:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    // Each mode keeps an archive of the library under a name of its own, so
    // the last build wrote the newest one.
    let object = || {
        let library = std::fs::read_dir(root.join("target/flux/release/deps"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension().is_some_and(|e| e == "flib")
                    && path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .contains("helper")
            })
            .max_by_key(|path| path.metadata().unwrap().modified().unwrap())
            .expect("the library's archive");
        let archive = flux_cli::flib::Archive::decode(&std::fs::read(library).unwrap()).unwrap();
        archive.object
    };
    let whole = release(None, Some("4"));
    // Four units, and one each for the functions of the program's own crate and
    // for its instances.
    assert!(whole.contains("backend units reused: 0/6"), "{whole}");
    assert!(object().is_none(), "nothing links the library's object");

    // The executable's dependency starts its backend after publishing its
    // metadata, as it would for a dependent library.
    let separate = release(Some("cutoff"), Some("4"));
    assert!(separate.contains("Metadata ready helper"), "{separate}");
    assert!(
        object().unwrap().starts_with(b"!<arch>\n"),
        "the library's units are packed as several objects"
    );

    // The profile's `codegen-units` reaches every crate of the graph and is
    // part of its configuration.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}[profile.release]\ncodegen-units=1\n"),
    )
    .unwrap();
    let separate = release(Some("cutoff"), None);
    assert!(separate.contains("Compiling helper"), "{separate}");
    assert!(!object().unwrap().starts_with(b"!<arch>\n"));
    release(None, None);

    let debug = |stable_symbols: bool, expected: &[u8]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "--timings", "-j4", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .env("FLUX_BACKEND_UNITS", "4")
            .env("FLUX_EXPERIMENT_LIBRARY_UNITS", "1");
        if stable_symbols {
            command.env("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1");
        } else {
            command.env_remove("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS");
        }
        let output = support::process::run(
            &mut command,
            root,
            "debug library units",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "debug library units");
        let executable = Command::new(root.join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&executable, "debug library executable");
        assert_eq!(executable.stdout, expected);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let (helper, reuse) = stderr
            .split_once("Compiling helper")
            .and_then(|(_, log)| log.split_once("backend units reused: "))
            .unwrap_or_else(|| panic!("{stderr}"));
        assert!(
            helper.contains("backend unit ownership transfer:"),
            "{stderr}"
        );
        reuse
            .split_once('/')
            .map(|(reused, _)| reused.parse::<usize>().unwrap())
            .unwrap_or_else(|| panic!("{stderr}"))
    };
    assert_eq!(debug(false, b"30 2 25 n0,n1,n2\ndropped 3\n"), 0);
    let library_source = root.join("helper/src/lib.rs");
    let source = std::fs::read_to_string(&library_source).unwrap();
    let source = source.replace("n + 0", "n + 2");
    std::fs::write(&library_source, &source).unwrap();
    let expected = b"32 2 25 n0,n1,n2\ndropped 3\n";
    assert!((1..4).contains(&debug(false, expected)));

    // Changing naming policies must rebuild the producer and consumer.
    assert_eq!(debug(true, expected), 0);
    std::fs::write(
        &library_source,
        format!("{source}\npub fn added() -> u32 {{ 93 }}\n"),
    )
    .unwrap();
    assert!((1..4).contains(&debug(true, expected)));
    assert_eq!(debug(false, expected), 0);
}
