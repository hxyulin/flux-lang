//! Unchanged Rayon runs parallel collections, borrowed iterators and scoped jobs.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

fn run(command: &mut Command, root: &Path, label: &str) -> Output {
    let output = support::process::run(command, root, label, Duration::from_secs(300)).completed();
    support::oracle::success(&output, label);
    output
}

#[test]
fn registry_rayon_matches_rustc() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/rayon-readiness"),
    );
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        r#"
[workspace]
[package]
name = "rayon-readiness-consumer"
version = "0.1.0"
edition = "2024"
[dependencies]
rayon = "=1.12.0"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        include_str!("fixtures/rayon/consumer.rs.txt"),
    )
    .unwrap();
    let manifest = root.join("Cargo.toml");
    run(
        Command::new("cargo")
            .args(["generate-lockfile", "--offline", "--manifest-path"])
            .arg(&manifest),
        root,
        "lock",
    );
    let metadata = run(
        Command::new("cargo")
            .args([
                "metadata",
                "--offline",
                "--locked",
                "--all-features",
                "--format-version",
                "1",
                "--manifest-path",
            ])
            .arg(&manifest),
        root,
        "metadata",
    );
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let package = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "rayon")
        .unwrap();
    assert_eq!(package["version"], "1.12.0");
    assert!(package["source"].as_str().unwrap().starts_with("registry+"));
    let mut originals = Vec::new();
    for package in metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["source"].is_string())
    {
        let upstream = Path::new(package["manifest_path"].as_str().unwrap())
            .parent()
            .unwrap();
        support::inventory::collect(&upstream.join("src"), &mut originals);
        originals.push((
            upstream.join("Cargo.toml"),
            std::fs::read(upstream.join("Cargo.toml")).unwrap(),
        ));
    }
    let lock = std::fs::read(root.join("Cargo.lock")).unwrap();
    let outcome = std::panic::catch_unwind(|| {
        run(
            Command::new("cargo")
                .args(["build", "--offline", "--locked", "--manifest-path"])
                .arg(&manifest),
            root,
            "rustc-build",
        );
        let expected = run(
            &mut Command::new(root.join("target/debug/rayon-readiness-consumer")),
            root,
            "rustc-run",
        );
        assert!(expected.stdout.ends_with(b"rayon scoped workers 17 23\n"));
        for profile in ["debug", "fast", "release"] {
            let plan = root.join(format!("plan-{profile}.json"));
            let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
            command
                .args([
                    "build",
                    "--offline",
                    "--macro-host-compiler",
                    "flux",
                    "-j1",
                    "--manifest-path",
                ])
                .arg(&manifest)
                .arg("--plan")
                .arg(&plan);
            match profile {
                "fast" => {
                    command.arg("--fast-build");
                }
                "release" => {
                    command.arg("--release");
                }
                _ => {}
            }
            run(&mut command, root, &format!("flux-build-{profile}"));
            let plan: serde_json::Value =
                serde_json::from_slice(&std::fs::read(plan).unwrap()).unwrap();
            assert_eq!(plan["kind"], "flux-native-prepared");
            assert_eq!(plan["macro_host_compiler"], "flux");
            assert!(
                plan["plan"]["units"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|unit| unit["target"]["name"] == "rayon")
            );
            let actual = run(
                &mut Command::new(
                    root.join(format!("target/flux/{profile}/rayon-readiness-consumer")),
                ),
                root,
                &format!("flux-run-{profile}"),
            );
            assert_eq!(actual.status.code(), expected.status.code());
            assert_eq!(actual.stdout, expected.stdout);
            assert_eq!(actual.stderr, expected.stderr);
        }
    });
    assert!(
        support::inventory::changed(&originals).is_empty(),
        "registry source bytes changed"
    );
    assert_eq!(std::fs::read(root.join("Cargo.lock")).unwrap(), lock);
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn specialization_objects_follow_dependency_and_source_edits() {
    let scratch = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/rayon-specialization-reuse"),
    );
    let root = scratch.path();
    for dir in ["compiler", "src", "leaf/src", "base/src", "bridge/src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let compiler = root.join("compiler/fluxc");
    let flux = root.join("compiler/flux");
    std::fs::copy(env!("CARGO_BIN_EXE_fluxc"), &compiler).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_flux"), &flux).unwrap();
    run(
        Command::new(&compiler)
            .arg("build-builtins")
            .current_dir(root)
            .env_remove("FLUX_BUILTINS_SOURCE"),
        root,
        "stage built-ins",
    );
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\n[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nrayon='=1.12.0'\nleaf={path='leaf'}\nbridge={path='bridge'}\n\
         [profile.dev]\npanic='abort'\ndebug=0\n",
    )
    .unwrap();
    std::fs::write(
        root.join("leaf/Cargo.toml"),
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("bridge/Cargo.toml"),
        "[package]\nname='bridge'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbase={path='../base'}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("bridge/src/lib.rs"),
        "pub fn extra() -> u32 { base::extra() }\n\
         struct Later(u32);\n\
         pub fn later() -> u32 {\n\
             let unwrap: fn(Option<Later>) -> Later = Option::unwrap;\n\
             unwrap(Some(Later(42))).0\n\
         }\n\
         // Requirements of an export that the link discards. They keep the\n\
         // graph above the size from which it is specialized on demand.\n\
         pub fn tables(words: &[String]) -> String {\n\
             use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque};\n\
             let mut counts: HashMap<String, u16> = HashMap::new();\n\
             let mut places: BTreeMap<u16, Vec<String>> = BTreeMap::new();\n\
             for word in words { *counts.entry(word.clone()).or_default() += 1; }\n\
             for (word, count) in counts { places.entry(count).or_default().push(word); }\n\
             let mut queue: VecDeque<(u16, Vec<String>)> = places.into_iter().collect();\n\
             queue.make_contiguous().sort_by(|a, b| b.1.cmp(&a.1));\n\
             let heap: BinaryHeap<(u16, Vec<String>)> = queue.into_iter().collect();\n\
             let set: BTreeSet<(u16, Vec<String>)> = heap.into_sorted_vec().into_iter().collect();\n\
             format!(\"{set:?}\")\n\
         }",
    )
    .unwrap();
    std::fs::write(
        root.join("build.rs"),
        r#"fn main() {
            println!("cargo:rerun-if-changed=build.rs");
            println!("cargo:rustc-link-search=native={}", env!("CARGO_MANIFEST_DIR"));
            println!("cargo:rustc-link-lib=static=flux_fixture");
        }"#,
    )
    .unwrap();
    let archive = |value: u32| {
        std::fs::write(
            root.join("native.c"),
            format!("unsigned native_value(void) {{ return {value}; }}"),
        )
        .unwrap();
        run(
            Command::new("cc")
                .args(["-c", "native.c", "-o", "native.o"])
                .current_dir(root),
            root,
            "compile the native function",
        );
        run(
            Command::new("ar")
                .args(["crs", "libflux_fixture.a", "native.o"])
                .current_dir(root),
            root,
            "write the native archive",
        );
    };
    let base = |value| {
        let callbacks = include_str!("../../../tests/run/shared_builtin_callbacks.rs");
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!("{callbacks}\npub fn extra() -> u32 {{ from_code({value}) }}"),
        )
        .unwrap();
    };
    let leaf = |value: u32, offset| {
        std::fs::write(
            root.join("leaf/src/lib.rs"),
            format!(
                "pub fn value() -> u32 {{ {value} }}\n\
                 pub fn generic<T: Into<u32>>(v: T) -> u32 {{ v.into() + {offset} }}\n"
            ),
        )
        .unwrap();
    };
    let source = |label| {
        let text = include_str!("fixtures/rayon/consumer.rs.txt").replacen(
            "fn main() {",
            &format!(
                "unsafe extern \"C\" {{ fn native_value() -> u32; }}\n\
                 fn main() {{\n\
                    println!(\"{label} {{}} {{}} {{}}\", leaf::value(), leaf::generic(4u8), bridge::extra());\n\
                    println!(\"native {{}}\", unsafe {{ native_value() }});\n\
                    println!(\"char {{}}\", char::from_u32(0x20ac).unwrap());"
            ),
            1,
        );
        std::fs::write(root.join("src/main.rs"), text).unwrap();
    };
    leaf(10, 1);
    base(90);
    archive(41);
    source("value");
    run(
        Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(root),
        root,
        "lock Rayon and its dependencies",
    );
    let build = |expected: &[u8]| {
        let output = run(
            Command::new(&flux)
                .args(["build", "--offline", "-j4", "--timings"])
                .current_dir(root)
                .env_remove("FLUX_BUILTINS_SOURCE")
                .env_remove("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT")
                .env("FLUX_DAEMON", "0")
                .env("FLUX_BACKEND_UNITS", "4")
                .env("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1")
                .env("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
            root,
            "build with dependency specializations",
        );
        let actual = run(
            Command::new(root.join("target/flux/debug/app")).current_dir(root),
            root,
            "run the specialized executable",
        );
        assert!(actual.stdout.starts_with(expected), "{actual:?}");
        (String::from_utf8(output.stderr).unwrap(), actual.stdout)
    };
    let reused_probe = "reused specialization probe objects";
    let reused_linked = "reused specialized executable objects";
    let relinked = "relinked with cached dependency specializations";
    let reused_inputs = "reused the specialization probe's link inputs";

    let (initial, _) = build(b"value 10 5 90\n");
    assert!(
        initial.contains("specialization probe lowering"),
        "{initial}"
    );
    let linked_probe = "linked specialization probe objects with native definitions";
    assert!(initial.contains(linked_probe), "{initial}");
    leaf(11, 1);
    let (updated, _) = build(b"value 11 5 90\nnative 41\n");
    assert!(updated.contains(relinked), "{updated}");
    assert!(updated.contains(reused_inputs), "{updated}");
    assert!(
        updated.contains("link with resolved native inputs"),
        "{updated}"
    );

    archive(42);
    leaf(12, 1);
    let (archive_edit, _) = build(b"value 12 5 90\nnative 42\n");
    assert!(archive_edit.contains(relinked), "{archive_edit}");
    assert!(
        archive_edit.contains("specialization probe link"),
        "{archive_edit}"
    );
    assert!(!archive_edit.contains(reused_inputs), "{archive_edit}");

    // A longer immediate moves the text that follows it. Run the probe
    // again even though the affected library still supplies no instances.
    leaf(12345678, 1);
    let (layout_edit, _) = build(b"value 12345678 5 90\n");
    assert!(layout_edit.contains(relinked), "{layout_edit}");
    assert!(
        layout_edit.contains("specialization probe link"),
        "{layout_edit}"
    );
    assert!(!layout_edit.contains(reused_inputs), "{layout_edit}");

    let payload = root.join("target/flux/debug/app.demand.dependency-specializations");
    let mut bytes = std::fs::read(&payload).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(payload, bytes).unwrap();
    leaf(12345679, 1);
    let (bad_payload, _) = build(b"value 12345679 5 90\n");
    assert!(!bad_payload.contains(relinked), "{bad_payload}");
    assert!(
        bad_payload.contains("demand specialization dependency IR"),
        "{bad_payload}"
    );

    let record = std::fs::read(root.join("target/flux/debug/app.fresh.json")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    for entry in [&record["demand"]["probe"], &record["demand"]["linked"][1]] {
        std::fs::write(entry[0][0].as_str().unwrap(), b"corrupt backend unit").unwrap();
    }
    leaf(12, 1);
    let (recovered, _) = build(b"value 12 5 90\n");
    assert!(
        recovered.contains("specialization probe lowering"),
        "{recovered}"
    );
    assert!(!recovered.contains(reused_probe), "{recovered}");
    assert!(!recovered.contains(reused_linked), "{recovered}");

    base(91);
    let (transitive_edit, _) = build(b"value 12 5 91\n");
    assert!(!transitive_edit.contains(relinked), "{transitive_edit}");
    assert!(
        transitive_edit.contains("demand specialization dependency IR"),
        "{transitive_edit}"
    );

    leaf(13, 2);
    let (generic_edit, _) = build(b"value 13 6 91\n");
    assert!(!generic_edit.contains(relinked), "{generic_edit}");
    assert!(!generic_edit.contains(reused_probe), "{generic_edit}");
    assert!(!generic_edit.contains(reused_linked), "{generic_edit}");

    source("edited");
    leaf(14, 2);
    let (source_edit, _) = build(b"edited 14 6 91\n");
    assert!(!source_edit.contains(relinked), "{source_edit}");
    assert!(!source_edit.contains(reused_probe), "{source_edit}");
    assert!(!source_edit.contains(reused_linked), "{source_edit}");

    // The caller still compiles, but its old return ABI would truncate the value.
    let path = root.join("leaf/src/lib.rs");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace("-> u32 { 14 }", "-> u64 { 4294967310 }"),
    )
    .unwrap();
    let (signature_edit, _) = build(b"edited 4294967310 6 91\n");
    let direct = "linked updated executable with cached dependency specializations";
    assert!(signature_edit.contains(direct), "{signature_edit}");
    assert!(!signature_edit.contains(relinked), "{signature_edit}");

    // Both source and interface change, but the new call before the Rayon
    // closures has no effect on the specializations required by the link.
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace(
            "value() -> u64 { 4294967310 }",
            "value(x: u64) -> u64 { 4294967310 + x }",
        ),
    )
    .unwrap();
    let caller = root.join("src/main.rs");
    let text = std::fs::read_to_string(&caller).unwrap();
    std::fs::write(&caller, text.replace("leaf::value()", "leaf::value(7)")).unwrap();
    let (arity_edit, _) = build(b"edited 4294967317 6 91\n");
    assert!(arity_edit.contains(direct), "{arity_edit}");
    assert!(
        !arity_edit.contains("specialization probe link"),
        "{arity_edit}"
    );
    assert!(
        !arity_edit.contains("demand specialization dependency IR"),
        "{arity_edit}"
    );
    assert!(!arity_edit.contains(reused_probe), "{arity_edit}");
    assert!(!arity_edit.contains(reused_linked), "{arity_edit}");

    // Make a previously dead instance reachable without changing its
    // library. A partial payload must fall back to discovery and lowering.
    let text = std::fs::read_to_string(&caller).unwrap();
    std::fs::write(
        &caller,
        text.replace("bridge::extra()", "bridge::extra() + bridge::later()"),
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("4294967310 + x", "4294967311 + x")).unwrap();
    let (expanded, actual) = build(b"edited 4294967318 6 133\n");
    assert!(
        expanded.contains("read compatible dependency specializations"),
        "{expanded}"
    );
    assert!(expanded.contains("specialization probe link"), "{expanded}");
    assert!(
        expanded.contains("demand specialization dependency IR"),
        "{expanded}"
    );
    assert!(!expanded.contains(direct), "{expanded}");
    run(
        Command::new("cargo")
            .args(["build", "--offline", "--locked"])
            .current_dir(root),
        root,
        "build the edited program with rustc",
    );
    let expected = run(
        Command::new(root.join("target/debug/app")).current_dir(root),
        root,
        "run the rustc executable",
    );
    assert_eq!(actual, expected.stdout);
}
