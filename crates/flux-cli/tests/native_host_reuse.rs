//! Reuse of host tools: build scripts still run, and macro consumers follow Cargo's freshness.
#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
mod support;
use std::{
    path::Path,
    process::{Command, Output},
    time::Duration,
};

struct Fixture(support::scratch::Scratch);
impl Fixture {
    fn new() -> Self {
        Self(support::scratch::Scratch::new(
            std::env::temp_dir().join("flux-host-reuse"),
        ))
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn write(&self, path: &str, content: &str) {
        let path = self.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    fn invoke(&self, action: &str, value: &str, arguments: &[&str]) -> Output {
        support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([action, "--offline", "--manifest-path"])
                .arg(self.path().join("Cargo.toml"))
                .args(arguments)
                .env("HOST_RUNTIME_VALUE", value)
                .env("HOST_COUNTER_PATH", self.path().join("macro-count.txt"))
                .env("HOST_INPUT_PATH", self.path().join("macro-input.txt"))
                .env(
                    "HOST_EMPTY_COUNTER_PATH",
                    self.path().join("empty-count.txt"),
                ),
            self.path(),
            "host",
            Duration::from_secs(120),
        )
        .completed()
    }
    fn prepare(&self, value: &str, arguments: &[&str]) -> String {
        let output = self.invoke("prepare", value, arguments);
        support::oracle::success(&output, "prepare native hosts");
        String::from_utf8(output.stderr).unwrap()
    }
}

/// A large host compiles as several units on several threads. The host must
/// not depend on the thread count, and an edit must reach it.
#[test]
fn large_macro_hosts_do_not_depend_on_the_job_count() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='macros'}\n");
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", macros::value!()); }\n",
    );
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    // More functions than the limit for a split, all reachable from the macro.
    const FUNCTIONS: u32 = 1_200;
    let write_macro = |base: u32| {
        let mut source = format!(
            "extern crate proc_macro;\n#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    format!(\"{{}}u32\", f0({FUNCTIONS})).parse().unwrap()\n}}\nfn f{FUNCTIONS}(x: u32) -> u32 {{ x + {base} }}\n"
        );
        for index in 0..FUNCTIONS {
            source += &format!(
                "fn f{index}(x: u32) -> u32 {{ if x == 0 {{ {index} }} else {{ f{}(x - 1) }} }}\n",
                index + 1
            );
        }
        f.write("macros/src/lib.rs", &source);
    };
    let host = || {
        let mut found = Vec::new();
        let mut pending = vec![f.path().join("target")];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Some(host) = path
                    .to_str()
                    .and_then(|path| path.strip_suffix(".host-exports.json"))
                {
                    found.push(std::fs::read(host).unwrap());
                }
            }
        }
        assert_eq!(found.len(), 1, "one macro host");
        found.remove(0)
    };
    let run = || {
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "large macro host consumer");
        String::from_utf8(output.stdout).unwrap()
    };
    write_macro(7);
    let one = f.invoke("build", "", &["-j1"]);
    support::oracle::success(&one, "build with one job");
    assert_eq!(run(), "7\n");
    let expected = host();
    std::fs::remove_dir_all(f.path().join("target")).unwrap();
    let eight = f.invoke("build", "", &["-j8"]);
    support::oracle::success(&eight, "build with eight jobs");
    assert_eq!(run(), "7\n");
    assert!(host() == expected, "the job count changed the host");
    // The job count is no input of the host either.
    let fresh = f.prepare("", &["-j1"]);
    assert!(fresh.contains("fresh flux host"), "{fresh}");
    write_macro(8);
    let edited = f.invoke("build", "", &["-j8"]);
    support::oracle::success(&edited, "build after an edit");
    assert_eq!(run(), "8\n");
    assert!(host() != expected, "the edit did not reach the host");
}

/// A script that runs as a JIT image sees what an executable would.
#[test]
fn build_scripts_see_their_own_process() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", env!(\"CHILD\")); }\n",
    );
    f.write(
        "build.rs",
        r#"
use std::process::{Command, exit};
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let program = std::env::current_exe().unwrap();
    if arguments.len() == 2 {
        // Started again by the script itself.
        print!("{}", arguments[1]);
        exit(7);
    }
    assert_eq!(arguments.len(), 1);
    assert!(arguments[0].ends_with("/build-script"), "{}", arguments[0]);
    assert_eq!(program.file_name().unwrap(), "build-script");
    assert_eq!(std::env::current_dir().unwrap().join("build.rs").exists(), true);
    assert_eq!(std::env::var("CARGO_PKG_NAME").unwrap(), "app");
    assert!(std::env::var("CARGO_BIN_NAME").is_err());
    assert!(std::env::var("OUT_DIR").unwrap().ends_with("/out"));
    let child = Command::new(program).arg("again").output().unwrap();
    assert_eq!(child.status.code(), Some(7));
    println!("cargo:rustc-env=CHILD={}", String::from_utf8(child.stdout).unwrap());
    let value = std::env::var("HOST_RUNTIME_VALUE").unwrap();
    println!("cargo:rerun-if-env-changed=HOST_RUNTIME_VALUE");
    if value == "fail" {
        eprintln!("the script failed");
        exit(3);
    }
}
"#,
    );
    let output = f.invoke("build", "1", &[]);
    support::oracle::success(&output, "build");
    let app = Command::new(f.path().join("target/flux/debug/app"))
        .output()
        .unwrap();
    assert_eq!(app.stdout, b"again\n");
    let mut scripts = Vec::new();
    for entry in std::fs::read_dir(f.path().join("target/flux/native-host")).unwrap() {
        let script = entry.unwrap().path().join("build-script");
        scripts.extend(std::fs::read(script).ok());
    }
    assert_eq!(scripts.len(), 1);
    assert_eq!(
        scripts[0].starts_with(b"#!"),
        cfg!(all(target_os = "macos", target_arch = "aarch64"))
    );
    // A second build finds the program and its output current.
    let again = f.invoke("build", "1", &[]);
    support::oracle::success(&again, "build again");
    let log = String::from_utf8_lossy(&again.stderr);
    assert!(log.contains("fresh build script app"), "{log}");
    let failed = f.invoke("build", "fail", &[]);
    assert!(!failed.status.success());
    let log = String::from_utf8_lossy(&failed.stderr);
    assert!(
        log.contains("fresh flux host") && log.contains("the script failed"),
        "{log}"
    );
}

#[test]
fn two_build_scripts_reuse_their_shared_library() {
    let fixture = Fixture::new();
    fixture.write(
        "Cargo.toml",
        "[workspace]\nmembers=['first','second','helper']\nresolver='3'\n",
    );
    fixture.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    fixture.write(
        "helper/src/lib.rs",
        "pub fn value() -> u32 { env!(\"HELPER_VALUE\").parse().unwrap() }\n",
    );
    fixture.write(
        "helper/build.rs",
        r#"
fn main() {
    println!("cargo:rerun-if-changed=value.txt");
    let value = std::fs::read_to_string("value.txt").unwrap();
    println!("cargo:rustc-env=HELPER_VALUE={value}");
}
"#,
    );
    fixture.write("helper/value.txt", "11");
    for package in ["first", "second"] {
        fixture.write(
            &format!("{package}/Cargo.toml"),
            &format!("[package]\nname='{package}'\nversion='0.1.0'\nedition='2024'\n[build-dependencies]\nhelper={{path='../helper'}}\n"),
        );
        fixture.write(&format!("{package}/src/main.rs"), "fn main() {}\n");
        fixture.write(
            &format!("{package}/build.rs"),
            r#"
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("value.txt"), helper::value().to_string()).unwrap();
}
"#,
        );
    }
    fixture.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='first'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n[[package]]\nname='second'\nversion='0.1.0'\ndependencies=['helper']\n",
    );

    let verify_outputs = |expected: &str| {
        let prepared: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixture.path().join("target/flux/native-prepared-plan.json")).unwrap(),
        )
        .unwrap();
        let values: Vec<_> = prepared["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|output| output["script"]["out_dir"].as_str())
            .map(|dir| Path::new(dir).join("value.txt"))
            .filter(|path| path.exists())
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(values, [expected, expected]);
    };

    let first = fixture.prepare("", &["--workspace", "-j2"]);
    assert_eq!(first.matches("Compiling helper\n").count(), 1, "{first}");
    assert_eq!(first.matches("Fresh helper\n").count(), 1, "{first}");
    verify_outputs("11");

    let artifacts = || {
        std::fs::read_dir(fixture.path().join("target/flux/native-host/flux-deps"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("helper-")
                    && entry.path().extension().is_some_and(|ext| ext == "flib")
            })
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
    };
    let first_artifacts = artifacts();
    assert_eq!(first_artifacts.len(), 1);

    fixture.write("helper/value.txt", "13");
    let edited = fixture.prepare("", &["--workspace", "-j2"]);
    assert_eq!(edited.matches("Compiling helper\n").count(), 1, "{edited}");
    assert_eq!(edited.matches("Fresh helper\n").count(), 1, "{edited}");
    verify_outputs("13");
    assert_eq!(artifacts(), first_artifacts);

    let optimized = fixture.prepare("", &["--workspace", "-j1", "--optimize-build-scripts"]);
    assert_eq!(
        optimized.matches("Fresh helper\n").count(),
        2,
        "{optimized}"
    );
    assert_eq!(
        optimized.matches("Compiling build_script_build\n").count(),
        2,
        "{optimized}"
    );
    verify_outputs("13");
    let repeated = fixture.prepare("", &["--workspace", "-j8", "--optimize-build-scripts"]);
    assert_eq!(
        repeated.matches("Fresh build_script_build\n").count(),
        2,
        "{repeated}"
    );
    assert_eq!(artifacts(), first_artifacts);
    verify_outputs("13");
}

#[test]
fn script_compilation_reuses_inputs_but_execution_observes_changes() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[build-dependencies]\nhelper={path='../helper'}\n");
    f.write("app/src/main.rs", "fn main(){}\n");
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "helper/src/lib.rs",
        "mod child; pub fn value()->u32{child::value()}\n",
    );
    f.write("helper/src/child.rs", "pub fn value()->u32{11}\n");
    f.write("prefix.txt", "prefix");
    f.write("app/build.rs", r#"
fn main(){
    let runs=std::fs::read_to_string("runs.txt").unwrap_or_default();
    std::fs::write("runs.txt",format!("{runs}x")).unwrap();
    let text=format!("{} {} {}",include_str!("../prefix.txt"),helper::value(),std::env::var("HOST_RUNTIME_VALUE").unwrap());
    std::fs::write("observed.txt",text).unwrap();
}
"#);
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    let first = f.prepare("first", &[]);
    assert!(!first.contains("fresh flux host"), "{first}");
    let second = f.prepare("second", &[]);
    assert!(second.contains("fresh flux host"), "{second}");
    assert_eq!(
        std::fs::read_to_string(f.path().join("app/runs.txt")).unwrap(),
        "xx"
    );
    assert_eq!(
        std::fs::read_to_string(f.path().join("app/observed.txt")).unwrap(),
        "prefix 11 second"
    );
    f.write("prefix.txt", "changed");
    let included = f.prepare("third", &[]);
    assert!(!included.contains("fresh flux host"), "{included}");
    assert_eq!(
        std::fs::read_to_string(f.path().join("app/observed.txt")).unwrap(),
        "changed 11 third"
    );
    f.write("helper/src/child.rs", "pub fn value()->u32{13}\n");
    let dependency = f.prepare("fourth", &[]);
    assert!(!dependency.contains("fresh flux host"), "{dependency}");
    assert_eq!(
        std::fs::read_to_string(f.path().join("app/observed.txt")).unwrap(),
        "changed 13 fourth"
    );
    let fresh = f.prepare("fifth", &[]);
    assert!(fresh.contains("fresh flux host"), "{fresh}");
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(f.path().join("target/flux/native-prepared-plan.json")).unwrap(),
    )
    .unwrap();
    let executable = report["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|output| output["artifact"].as_str())
        .find(|path| path.ends_with("/build-script"))
        .unwrap();
    std::fs::write(format!("{executable}.host-fresh.json"), "malformed record").unwrap();
    let malformed = f.prepare("sixth", &[]);
    assert!(!malformed.contains("fresh flux host"), "{malformed}");
    // Adding an alternative module candidate must invalidate the executable.
    f.write("helper/src/child/mod.rs", "pub fn value()->u32{17}\n");
    let ambiguous = f.invoke("prepare", "sixth", &[]);
    assert!(
        !ambiguous.status.success(),
        "ambiguous module must not reuse a host"
    );
}

#[test]
fn cold_macro_hosts_wait_for_scripts_and_track_object_settings() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','left','right']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleft={path='../left'}\nright={path='../right'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { let _: [u8; 42] = [0; left::value!() + right::value!()]; println!(\"{}\", left::value!() + right::value!()); }",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['left','right']\n[[package]]\nname='left'\nversion='0.1.0'\n[[package]]\nname='right'\nversion='0.1.0'\n");
    let script = |name: &str, value: u32| {
        f.write(
            &format!("{name}/build.rs"),
            &format!("fn main() {{ println!(\"cargo:rustc-env=MACRO_VALUE={value}\"); }}"),
        );
    };
    for (name, value) in [("left", 12), ("right", 30)] {
        f.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n"),
        );
        script(name, value);
        f.write(
            &format!("{name}/src/lib.rs"),
            r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    env!("MACRO_VALUE").parse().unwrap()
}"#,
        );
    }
    let invoke = |action: &str, debug: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args([action, "--offline", "--timings", "-j4", "--manifest-path"])
            .arg(f.path().join("Cargo.toml"))
            .env("FLUX_DAEMON", "0")
            .env("FLUX_EXPERIMENT_COMPACT_DEBUG", "1")
            .env_remove("FLUX_EXPERIMENT_DEBUG_MACRO_HOSTS");
        if debug {
            command.env("FLUX_EXPERIMENT_DEBUG_MACRO_HOSTS", "1");
        }
        support::process::run(
            &mut command,
            f.path(),
            "cold-hosts",
            Duration::from_secs(120),
        )
        .completed()
    };
    let first = invoke("check", true);
    support::oracle::success(&first, "check generated macro inputs");
    let log = String::from_utf8_lossy(&first.stderr);
    assert!(log.contains("scheduling native hosts in parallel"), "{log}");
    for debug in [true, false] {
        let build = invoke("build", debug);
        support::oracle::success(&build, "build with generated macro inputs");
        let log = String::from_utf8_lossy(&build.stderr);
        // Fresh hosts are checked in order. Rebuilding the first stale host
        // moves the second to a worker.
        assert_eq!(
            log.contains("scheduling native hosts in parallel"),
            !debug,
            "{log}"
        );
        assert!(!log.contains("started the target graph"), "{log}");
        for name in ["left", "right"] {
            assert_eq!(
                log.contains(&format!("fresh flux host {name}")),
                debug,
                "{log}"
            );
        }
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "macro consumer");
        assert_eq!(output.stdout, b"42\n");
    }
    script("right", 31);
    let invalid = invoke("check", false);
    let log = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        !invalid.status.success() && log.contains("mismatched types"),
        "{log}"
    );
}

/// Hosts are checked together, and a stale one keeps its place in plan order:
/// only the hosts before it are accepted without being looked at again.
#[test]
fn hosts_checked_together_rebuild_only_the_stale_one() {
    let f = Fixture::new();
    let names = ["first", "second", "third"];
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','first','second','third']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nfirst={path='../first'}\nsecond={path='../second'}\nthird={path='../third'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { println!(\"{} {} {}\", first::value!(), second::value!(), third::value!()); }\n",
    );
    let mut lock = String::from(
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['first','second','third']\n",
    );
    let host = |name: &str, value: u32| {
        f.write(
            &format!("{name}/src/lib.rs"),
            &format!(
                "extern crate proc_macro;\n#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \"{value}u32\".parse().unwrap()\n}}\n"
            ),
        );
    };
    for (index, name) in names.iter().enumerate() {
        f.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n"),
        );
        host(name, index as u32 + 1);
        lock.push_str(&format!("[[package]]\nname='{name}'\nversion='0.1.0'\n"));
    }
    f.write("Cargo.lock", &lock);
    let build = |stale: Option<&str>, expected: &str| {
        let output = f.invoke("build", "", &["-j4"]);
        support::oracle::success(&output, expected);
        let log = String::from_utf8(output.stderr).unwrap();
        for name in names {
            assert_eq!(
                log.contains(&format!("fresh flux host {name}")),
                stale != Some(name),
                "{expected}: {log}"
            );
        }
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, expected);
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    };
    support::oracle::success(&f.invoke("build", "", &["-j4"]), "first build");
    build(None, "1 2 3\n");
    for (stale, expected) in [
        ("second", "1 20 3\n"),
        ("first", "10 20 3\n"),
        ("third", "10 20 30\n"),
    ] {
        let value = match stale {
            "first" => 10,
            "second" => 20,
            _ => 30,
        };
        host(stale, value);
        build(Some(stale), expected);
        build(None, expected);
    }
}

/// The files of the last request are read before they are asked for. An edit
/// that keeps the size and the modification time still has to be seen, and a
/// damaged list must not matter.
/// A workspace whose binary prints what a procedural macro and a library give.
fn macro_and_library_workspace(f: &Fixture) {
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','macros','helper']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='../macros'}\nhelper={path='../helper'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { println!(\"{} {}\", macros::value!(), helper::value()); }\n",
    );
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper','macros']\n[[package]]\nname='helper'\nversion='0.1.0'\n[[package]]\nname='macros'\nversion='0.1.0'\n");
}

/// The files with one extension that the last builds of `f` left.
fn outputs(f: &Fixture, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut directories = vec![f.path().join("target/flux")];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                directories.push(entry.path());
            } else if entry
                .path()
                .extension()
                .is_some_and(|name| name == extension)
            {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// Nothing in these requests is two seconds old, so each has to read all
/// outputs, and may do so once.
#[test]
fn requests_right_after_a_build_see_replaced_outputs() {
    let f = Fixture::new();
    macro_and_library_workspace(&f);
    let sources = |host: u32, helper: u32| {
        f.write("macros/src/lib.rs", &format!("extern crate proc_macro;\n#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{ \"{host}u32\".parse().unwrap() }}\n"));
        f.write(
            "helper/src/lib.rs",
            &format!("pub fn value() -> u32 {{ {helper} }}\n"),
        );
    };
    let build = |expected: &str| {
        let output = f.invoke("build", "", &["-j4"]);
        support::oracle::success(&output, expected);
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, expected);
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    };
    sources(1, 5);
    build("1 5\n");
    build("1 5\n");
    let libraries = outputs(&f, "flib");
    assert!(!libraries.is_empty());
    let executable = f.path().join("target/flux/debug/app");
    for path in libraries.iter().chain([&executable]) {
        let bytes = std::fs::read(path).unwrap();
        let modified = std::fs::metadata(path).unwrap().modified().unwrap();
        for position in [bytes.len() / 4, bytes.len() / 2, bytes.len() - 1] {
            let mut damaged = bytes.clone();
            damaged[position] ^= 0x55;
            std::fs::write(path, &damaged).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(modified).unwrap();
            build("1 5\n");
            assert_ne!(std::fs::read(path).unwrap(), damaged, "{}", path.display());
        }
    }
    sources(2, 6);
    build("2 6\n");
    sources(3, 6);
    build("3 6\n");
    sources(3, 7);
    build("3 7\n");
}

#[test]
fn files_read_ahead_never_hide_an_edit() {
    let f = Fixture::new();
    macro_and_library_workspace(&f);
    let time = std::time::SystemTime::now() - Duration::from_secs(3600);
    let write = |path: &str, content: &str| {
        f.write(path, content);
        let path = f.path().join(path);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    };
    let host = |value: u32| {
        let body = format!(
            "extern crate proc_macro;\n#[proc_macro]\npub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \"{value}u32\".parse().unwrap()\n}}\n"
        );
        write("macros/src/lib.rs", &body);
    };
    let helper = |value: u32| {
        let body = format!("pub fn value() -> u32 {{ {value} }}\n");
        write("helper/src/lib.rs", &body);
    };
    let build = |expected: &str| {
        let output = f.invoke("build", "", &["-j4"]);
        support::oracle::success(&output, expected);
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, expected);
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    };
    let lists = || -> Vec<_> {
        std::fs::read_dir(f.path().join("target/flux/plans"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|name| name == "dev"))
            .collect()
    };
    host(1);
    helper(5);
    build("1 5\n");
    // Only settled files can be read ahead.
    std::thread::sleep(Duration::from_millis(2100));
    build("1 5\n");
    let lists = lists();
    let [list] = &lists[..] else {
        panic!("one list of files for one command");
    };
    let recorded = std::fs::read_to_string(list).unwrap();
    for kind in ["Host", "Library", "Executable"] {
        assert!(recorded.contains(kind), "{recorded}");
    }
    helper(6);
    build("1 6\n");
    host(2);
    build("2 6\n");
    for damaged in ["", "[[\"Library\"", "[[\"Library\",\"/missing.flib\"]]"] {
        std::fs::write(list, damaged).unwrap();
        build("2 6\n");
    }
    helper(7);
    build("2 7\n");
}

/// A workspace whose binary uses a library and a procedural macro whose crate
/// has a build script. With `plain_script` the library has one too.
fn overlap_workspace(f: &Fixture, plain_script: bool) {
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','plain','macros']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nplain={path='../plain'}\nmacros={path='../macros'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", plain::value() + macros::value!()); }\n",
    );
    f.write(
        "plain/Cargo.toml",
        "[package]\nname='plain'\nversion='0.1.0'\nedition='2024'\n",
    );
    if plain_script {
        f.write(
            "plain/build.rs",
            "fn main() { println!(\"cargo:rustc-env=PLAIN_VALUE=30\"); println!(\"cargo:rustc-cfg=generated\"); }\n",
        );
        f.write(
            "plain/src/lib.rs",
            "#[cfg(generated)]\npub fn value() -> u32 { env!(\"PLAIN_VALUE\").parse().unwrap() }\n",
        );
    } else {
        f.write("plain/src/lib.rs", "pub fn value() -> u32 { 30 }\n");
    }
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write(
        "macros/build.rs",
        "fn main() { println!(\"cargo:rustc-env=MACRO_VALUE=12\"); }\n",
    );
    f.write(
        "macros/src/lib.rs",
        r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    env!("MACRO_VALUE").parse().unwrap()
}"#,
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros','plain']\n[[package]]\nname='macros'\nversion='0.1.0'\n[[package]]\nname='plain'\nversion='0.1.0'\n");
}

fn build_overlap_workspace(f: &Fixture, jobs: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["build", "--offline", "--timings", jobs, "--manifest-path"])
        .arg(f.path().join("Cargo.toml"))
        .env("FLUX_DAEMON", "0");
    support::process::run(&mut command, f.path(), "overlap", Duration::from_secs(120)).completed()
}

#[test]
fn target_crates_start_while_macro_hosts_compile() {
    for plain_script in [false, true] {
        let f = Fixture::new();
        overlap_workspace(&f, plain_script);
        let executable = f.path().join("target/flux/debug/app");
        let run = || {
            let output = Command::new(&executable).output().unwrap();
            support::oracle::success(&output, "macro consumer");
            output.stdout
        };
        let clean = build_overlap_workspace(&f, "-j4");
        support::oracle::success(&clean, "clean build beside macro hosts");
        let log = String::from_utf8_lossy(&clean.stderr);
        assert!(
            log.contains("started the target graph beside the build scripts"),
            "{log}"
        );
        // Each crate waits for its own host, and the consumer for both.
        let position = |text: &str| log.find(text).unwrap_or_else(|| panic!("{text}: {log}"));
        if plain_script {
            assert!(
                position("build script plain run") < position("Compiling plain\n"),
                "{log}"
            );
        }
        assert!(
            position("macro host macros compile") < position("Compiling macros\n"),
            "{log}"
        );
        assert!(
            position("Compiling macros\n") < position("Compiling app\n"),
            "{log}"
        );
        assert_eq!(run(), b"42\n");
        let overlapped = std::fs::read(&executable).unwrap();

        let fresh = build_overlap_workspace(&f, "-j4");
        support::oracle::success(&fresh, "fresh build");
        let log = String::from_utf8_lossy(&fresh.stderr);
        assert!(!log.contains("started the target graph"), "{log}");
        assert!(!log.contains("scheduling native hosts"), "{log}");
        assert!(log.contains("Fresh app"), "{log}");

        // One job prepares every host before the first target crate.
        std::fs::remove_dir_all(f.path().join("target")).unwrap();
        let serial = build_overlap_workspace(&f, "-j1");
        support::oracle::success(&serial, "clean build with one job");
        let log = String::from_utf8_lossy(&serial.stderr);
        assert!(!log.contains("started the target graph"), "{log}");
        assert_eq!(run(), b"42\n");
        assert!(
            overlapped == std::fs::read(&executable).unwrap(),
            "the executable depends on the host schedule"
        );
    }
}

/// A binary whose libraries are `plain`, with no build script, and `middle`,
/// which uses `scripted`. The script of `scripted` is `script`.
fn late_script_workspace(f: &Fixture, scripted_manifest: &str, script: &str) {
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','plain','middle','scripted']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nplain={path='../plain'}\nmiddle={path='../middle'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { println!(\"{} {}\", plain::value(), middle::value()); }\n",
    );
    f.write(
        "plain/Cargo.toml",
        "[package]\nname='plain'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("plain/src/lib.rs", "pub fn value() -> u32 { 1 }\n");
    f.write(
        "middle/Cargo.toml",
        "[package]\nname='middle'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nscripted={path='../scripted'}\n",
    );
    f.write(
        "middle/src/lib.rs",
        "pub fn value() -> u32 { scripted::VALUE + scripted::generated() }\n",
    );
    f.write(
        "scripted/Cargo.toml",
        &format!(
            "[package]\nname='scripted'\nversion='0.1.0'\nedition='2024'\n{scripted_manifest}"
        ),
    );
    f.write("scripted/build.rs", script);
    f.write(
        "scripted/src/lib.rs",
        "#[cfg(wide)] pub const VALUE: u32 = 40;\n#[cfg(not(wide))] pub const VALUE: u32 = 20;\ninclude!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['middle','plain']\n[[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['scripted']\n[[package]]\nname='plain'\nversion='0.1.0'\n[[package]]\nname='scripted'\nversion='0.1.0'\n");
}

/// A build script that writes a source file, sets a `cfg` and takes longer
/// than `plain` needs to compile.
fn slow_script(value: u32, directives: &str) -> String {
    format!(
        r#"fn main() {{
    std::thread::sleep(std::time::Duration::from_secs(2));
    let directory = std::env::var("OUT_DIR").unwrap();
    let source = "pub fn generated() -> u32 {{ {value} }}";
    std::fs::write(std::path::Path::new(&directory).join("generated.rs"), source).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
    {directives}
}}
"#
    )
}

#[test]
fn a_target_crate_waits_only_for_its_own_build_script() {
    let wide = r#"println!("cargo:rustc-cfg=wide");"#;
    let f = Fixture::new();
    late_script_workspace(&f, "", &slow_script(2, wide));
    let executable = f.path().join("target/flux/debug/app");
    let run = || {
        let output = Command::new(&executable).output().unwrap();
        support::oracle::success(&output, "script consumer");
        String::from_utf8(output.stdout).unwrap()
    };
    let clean = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&clean, "clean build beside a build script");
    let log = String::from_utf8_lossy(&clean.stderr);
    let position = |text: &str| log.find(text).unwrap_or_else(|| panic!("{text}: {log}"));
    assert!(
        position("Compiling plain\n") < position("build script scripted run"),
        "{log}"
    );
    assert!(
        position("build script scripted run") < position("Compiling scripted\n"),
        "{log}"
    );
    assert!(
        position("Compiling scripted\n") < position("Compiling middle\n"),
        "{log}"
    );
    assert_eq!(run(), "1 42\n");
    let overlapped = std::fs::read(&executable).unwrap();

    // The archives have the names that a build after the script gives them.
    let fresh = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&fresh, "fresh build");
    let log = String::from_utf8_lossy(&fresh.stderr);
    for name in ["plain", "scripted", "middle", "app"] {
        assert!(log.contains(&format!("Fresh {name}\n")), "{name}: {log}");
    }
    std::fs::remove_dir_all(f.path().join("target")).unwrap();
    let serial = build_overlap_workspace(&f, "-j1");
    support::oracle::success(&serial, "clean build with one job");
    assert!(
        overlapped == std::fs::read(&executable).unwrap(),
        "the executable depends on the host schedule"
    );

    // The script that runs again chooses another `cfg` and source.
    f.write("scripted/build.rs", &slow_script(3, ""));
    let edited = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&edited, "build after a script edit");
    assert_eq!(run(), "1 23\n");
}

#[test]
fn a_late_build_script_can_ask_for_a_native_library() {
    let native = r#"println!("cargo:rustc-link-lib=System");"#;
    let f = Fixture::new();
    late_script_workspace(&f, "", &slow_script(2, native));
    let executable = f.path().join("target/flux/debug/app");
    let clean = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&clean, "clean build with a late native library");
    let log = String::from_utf8_lossy(&clean.stderr);
    assert!(
        log.contains("building again for the native libraries of a build script"),
        "{log}"
    );
    let output = Command::new(&executable).output().unwrap();
    assert_eq!(output.stdout, b"1 22\n");
    let overlapped = std::fs::read(&executable).unwrap();
    let fresh = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&fresh, "fresh build with a native library");
    let log = String::from_utf8_lossy(&fresh.stderr);
    assert!(log.contains("Fresh app\n"), "{log}");
    std::fs::remove_dir_all(f.path().join("target")).unwrap();
    let serial = build_overlap_workspace(&f, "-j1");
    support::oracle::success(&serial, "serial build with a native library");
    assert!(overlapped == std::fs::read(&executable).unwrap());

    // A package with a `links` key says so beforehand.
    let f = Fixture::new();
    late_script_workspace(&f, "links='System'\n", &slow_script(2, native));
    let clean = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&clean, "clean build of a `links` package");
    let log = String::from_utf8_lossy(&clean.stderr);
    assert!(!log.contains("started the target graph"), "{log}");
    assert!(!log.contains("building again"), "{log}");
}

#[test]
fn a_failed_build_script_stops_a_started_target_graph() {
    let f = Fixture::new();
    late_script_workspace(&f, "", &slow_script(2, r#"panic!("the script gives up");"#));
    let failed = build_overlap_workspace(&f, "-j4");
    let log = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{log}");
    assert!(log.contains("started the target graph"), "{log}");
    assert!(log.contains("the script gives up"), "{log}");
    assert!(!log.contains("Compiling scripted\n"), "{log}");
    assert!(!log.contains("Compiling app\n"), "{log}");

    f.write("scripted/build.rs", &slow_script(2, ""));
    let fixed = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&fixed, "build after fixing the script");
    let output = Command::new(f.path().join("target/flux/debug/app"))
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"1 22\n");
}

#[test]
fn failed_macro_host_stops_a_started_target_graph() {
    let f = Fixture::new();
    overlap_workspace(&f, false);
    f.write(
        "macros/src/lib.rs",
        r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let broken: u32 = "not a number";
    env!("MACRO_VALUE").parse().unwrap()
}"#,
    );
    let failed = build_overlap_workspace(&f, "-j4");
    let log = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{log}");
    assert!(log.contains("started the target graph"), "{log}");
    assert!(log.contains("mismatched types"), "{log}");
    assert!(
        log.contains("cannot compile procedural macro host with flux"),
        "{log}"
    );
    assert!(!log.contains("Compiling app"), "{log}");
    assert!(!f.path().join("target/flux/debug/app").exists());

    // The corrected host builds, and the library compiled beside the failed
    // one is reused.
    f.write(
        "macros/src/lib.rs",
        r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    env!("MACRO_VALUE").parse().unwrap()
}"#,
    );
    let fixed = build_overlap_workspace(&f, "-j4");
    support::oracle::success(&fixed, "build after fixing the macro host");
    let output = Command::new(f.path().join("target/flux/debug/app"))
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"42\n");
}

#[test]
fn target_error_beside_macro_hosts_fails_the_build() {
    let f = Fixture::new();
    overlap_workspace(&f, false);
    f.write(
        "plain/src/lib.rs",
        "pub fn value() -> u32 { let broken: u32 = \"not a number\"; broken }\n",
    );
    let failed = build_overlap_workspace(&f, "-j4");
    let log = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{log}");
    assert!(log.contains("mismatched types"), "{log}");
    assert!(log.contains("compilation of plain failed"), "{log}");
    assert!(!log.contains("Compiling app"), "{log}");
}

#[test]
fn shared_build_scripts_run_beside_macro_hosts() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['first','second','helper','macros']\nresolver='3'\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("helper/src/lib.rs", "pub fn value() -> u32 { 21 }\n");
    for package in ["first", "second"] {
        f.write(
            &format!("{package}/Cargo.toml"),
            &format!("[package]\nname='{package}'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={{path='../macros'}}\n[build-dependencies]\nhelper={{path='../helper'}}\n"),
        );
        f.write(
            &format!("{package}/src/main.rs"),
            "fn main() { println!(\"{}\", macros::value!() + env!(\"HELPER_VALUE\").parse::<u32>().unwrap()); }\n",
        );
        f.write(
            &format!("{package}/build.rs"),
            "fn main() { println!(\"cargo:rustc-env=HELPER_VALUE={}\", helper::value()); }\n",
        );
    }
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write(
        "macros/src/lib.rs",
        r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    "21".parse().unwrap()
}"#,
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='first'\nversion='0.1.0'\ndependencies=['helper','macros']\n[[package]]\nname='helper'\nversion='0.1.0'\n[[package]]\nname='macros'\nversion='0.1.0'\n[[package]]\nname='second'\nversion='0.1.0'\ndependencies=['helper','macros']\n");
    let build = |jobs: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "--timings", "--workspace", jobs])
            .arg("--manifest-path")
            .arg(f.path().join("Cargo.toml"))
            .env("FLUX_DAEMON", "0");
        support::process::run(&mut command, f.path(), "shared", Duration::from_secs(120))
            .completed()
    };
    let clean = build("-j4");
    support::oracle::success(&clean, "shared scripts beside a macro host");
    let log = String::from_utf8_lossy(&clean.stderr);
    assert!(log.contains("scheduling native hosts in parallel"), "{log}");
    // The two scripts share one host library. The workspace also builds
    // `helper` for the target.
    assert_eq!(log.matches("Fresh helper\n").count(), 1, "{log}");
    assert_eq!(log.matches("Compiling helper\n").count(), 2, "{log}");
    for package in ["first", "second"] {
        let output = Command::new(f.path().join("target/flux/debug").join(package))
            .output()
            .unwrap();
        support::oracle::success(&output, "shared script consumer");
        assert_eq!(output.stdout, b"42\n");
    }
    let fresh = build("-j4");
    support::oracle::success(&fresh, "fresh shared scripts");
    let log = String::from_utf8_lossy(&fresh.stderr);
    assert!(!log.contains("Compiling"), "{log}");
}

#[test]
fn build_scripts_probe_the_compiler_like_autocfg() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    );
    // autocfg asks for the verbose version, then pipes each probe to a
    // compilation that emits LLVM IR.
    f.write(
        "build.rs",
        r#"use std::io::Write;
use std::process::{Command, Stdio};
fn main() {
    let rustc = std::env::var_os("RUSTC").unwrap();
    let version = Command::new(&rustc).args(["--version", "--verbose"]).output().unwrap();
    assert!(version.status.success(), "could not execute rustc");
    assert!(String::from_utf8(version.stdout).unwrap().lines().any(|line| line.starts_with("release: ")));
    let out = std::env::var_os("OUT_DIR").unwrap();
    let probe = |code: &str| {
        let mut child = Command::new(&rustc)
            .args(["--crate-name", "probe", "--crate-type=lib", "--out-dir"])
            .arg(&out)
            .args(["--emit=llvm-ir", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(code.as_bytes()).unwrap();
        child.wait().unwrap().success()
    };
    println!("cargo:rustc-check-cfg=cfg(has_total_cmp)");
    println!("cargo:rustc-check-cfg=cfg(has_missing)");
    if probe("pub fn probe() { let _ = 1f64.total_cmp(&2f64); }") {
        println!("cargo:rustc-cfg=has_total_cmp");
    }
    if probe("pub fn probe() { let _ = 1f64.no_such_method(); }") {
        println!("cargo:rustc-cfg=has_missing");
    }
}
"#,
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{} {}\", cfg!(has_total_cmp), cfg!(has_missing)); }\n",
    );
    let built = f.invoke("build", "", &[]);
    support::oracle::success(&built, "build with compiler probes");
    let output = Command::new(f.path().join("target/flux/debug/app"))
        .output()
        .unwrap();
    support::oracle::success(&output, "probed configuration");
    assert_eq!(output.stdout, b"true false\n");
}

#[test]
fn macro_host_reuse_tracks_generated_root_inputs() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','macros']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='../macros'}\n");
    f.write(
        "app/src/main.rs",
        "fn main(){println!(\"{}\",macros::value!());}\n",
    );
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    let source = r#"
extern crate proc_macro;
mod helper;
#[proc_macro]
pub fn value(_:proc_macro::TokenStream)->proc_macro::TokenStream{
    let runtime=std::env::var("HOST_RUNTIME_VALUE").unwrap();
    format!("{}",helper::value()+runtime.parse::<u32>().unwrap()).parse().unwrap()
}
"#;
    f.write("macros/src/lib.rs", source);
    f.write("macros/src/helper.rs", "pub fn value()->u32{10}\n");
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    // As with Cargo, a variable the host reads on its own is not an input:
    // the consumer stays fresh until its source changes.
    for (value, expected, fresh, edit) in [
        ("1", "11\n", false, false),
        ("2", "11\n", true, false),
        ("2", "12\n", true, true),
    ] {
        if edit {
            f.write(
                "app/src/main.rs",
                "fn main(){println!(\"{}\", macros::value!());}\n",
            );
        }
        let built = f.invoke("build", value, &[]);
        support::oracle::success(&built, "build with native macro");
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!(stderr.contains("fresh flux host macros"), fresh, "{stderr}");
        assert_eq!(stderr.contains("Fresh app"), fresh && !edit, "{stderr}");
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "macro consumer");
        assert_eq!(output.stdout, expected.as_bytes());
    }
    f.write(
        "macros/src/lib.rs",
        &source.replace("helper::value()+runtime", "helper::value()+1+runtime"),
    );
    let root = f.prepare("2", &[]);
    assert!(!root.contains("fresh flux host macros"), "{root}");
    let cached = f.prepare("2", &[]);
    assert!(cached.contains("fresh flux host macros"), "{cached}");
    f.write("macros/src/helper.rs", "pub fn value()->u32{20}\n");
    let module = f.prepare("2", &[]);
    assert!(!module.contains("fresh flux host macros"), "{module}");
    let report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(f.path().join("target/flux/native-prepared-plan.json")).unwrap(),
    )
    .unwrap();
    let executable = report["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|output| output["artifact"].as_str())
        .find(|path| path.ends_with("/host"))
        .unwrap();
    std::fs::write(executable, b"corrupt host").unwrap();
    let corrupt = f.prepare("2", &[]);
    assert!(!corrupt.contains("fresh flux host macros"), "{corrupt}");
}

#[test]
fn macro_consumers_are_fresh_until_their_inputs_change() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[workspace]\nmembers=['app','macros','helper','leaf']\ndefault-members=['app']\nresolver='3'\n");
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='../macros'}\nhelper={path='../helper'}\n");
    f.write(
        "app/src/main.rs",
        "fn main(){println!(\"{} {}\",macros::value!(),helper::value());}\n",
    );
    f.write("helper/Cargo.toml", "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n");
    f.write(
        "helper/src/lib.rs",
        "pub fn value()->u32{leaf::value()+1}\n",
    );
    f.write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("leaf/src/lib.rs", "pub fn value()->u32{100}\n");
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write(
        "macros/src/lib.rs",
        r#"
extern crate proc_macro;
#[proc_macro]
pub fn value(_:proc_macro::TokenStream)->proc_macro::TokenStream {
    let counter=std::env::var("HOST_COUNTER_PATH").unwrap();
    let previous=std::fs::read_to_string(&counter).unwrap_or_default();
    std::fs::write(&counter,format!("{previous}x")).unwrap();
    let runtime=std::env::var("HOST_RUNTIME_VALUE").unwrap();
    if runtime=="diagnostic" {
        return "compile_error!(\"host reuse probe diagnostic\")".parse().unwrap();
    }
    if runtime=="malformed" {
        return "1 +".parse().unwrap();
    }
    let input=std::fs::read_to_string(std::env::var("HOST_INPUT_PATH").unwrap()).unwrap();
    let value=input.parse::<u32>().unwrap()+runtime.parse::<u32>().unwrap();
    format!("{value}u32").parse().unwrap()
}
"#,
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper','macros']\n[[package]]\nname='helper'\nversion='0.1.0'\ndependencies=['leaf']\n[[package]]\nname='leaf'\nversion='0.1.0'\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    f.write("macro-input.txt", "10");
    // Like Cargo, the consumer of a host stays fresh until its own source or
    // its dependencies change: what the host reads on its own goes unnoticed.
    let mut counter = 0;
    let mut edits = 0;
    let mut edit = |f: &Fixture| {
        edits += 1;
        f.write(
            "app/src/main.rs",
            &format!(
                "fn main(){{println!(\"{{}} {{}}\",macros::value!(),helper::value());}}\n{}",
                "\n".repeat(edits)
            ),
        );
    };
    // A dependency's code change relinks the consumer without expanding it.
    for (step, value, expected, fresh, expands) in [
        ("initial", "1", "11 101\n", false, true),
        ("identical", "1", "11 101\n", true, false),
        ("environment", "2", "11 101\n", true, false),
        ("file", "2", "11 101\n", true, false),
        ("source", "2", "22 101\n", false, true),
        ("identical_again", "2", "22 101\n", true, false),
        ("transitive", "2", "22 201\n", false, false),
    ] {
        match step {
            "file" => f.write("macro-input.txt", "20"),
            "source" => edit(&f),
            "transitive" => f.write("leaf/src/lib.rs", "pub fn value()->u32{200}\n"),
            _ => {}
        }
        let built = f.invoke("build", value, &[]);
        support::oracle::success(&built, step);
        let stderr = String::from_utf8_lossy(&built.stderr);
        assert_eq!(stderr.contains("Fresh app"), fresh, "{step}: {stderr}");
        if step != "initial" {
            assert!(
                stderr.contains("fresh flux host macros"),
                "{step}: {stderr}"
            );
        }
        let current = std::fs::read_to_string(f.path().join("macro-count.txt"))
            .unwrap()
            .len();
        if expands {
            assert!(current > counter, "{step}: skipped macro execution");
        } else {
            assert_eq!(current, counter, "{step}: ran the macro again");
        }
        counter = current;
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, step);
        assert_eq!(output.stdout, expected.as_bytes(), "{step}");
    }
    for value in ["diagnostic", "malformed"] {
        edit(&f);
        let failed = f.invoke("build", value, &[]);
        assert!(
            !failed.status.success(),
            "{value}: reused an earlier successful target"
        );
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !stderr.contains("Reused app after expansion"),
            "{value}: {stderr}"
        );
        if value == "diagnostic" {
            assert!(stderr.contains("host reuse probe diagnostic"), "{stderr}");
        }
        let current = std::fs::read_to_string(f.path().join("macro-count.txt"))
            .unwrap()
            .len();
        assert!(current > counter, "{value}: skipped macro execution");
        counter = current;
    }
}

#[test]
fn macro_reexports_and_empty_expansions_are_fresh() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','adapter','macros']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml","[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nadapter={path='../adapter'}\n");
    f.write("adapter/Cargo.toml","[package]\nname='adapter'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='../macros'}\n");
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write("Cargo.lock","version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['adapter']\n[[package]]\nname='adapter'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    f.write(
        "app/src/main.rs",
        "fn main(){println!(\"{}\",adapter::value());}",
    );
    f.write(
        "adapter/src/lib.rs",
        "pub use macros::{value,empty};pub fn value()->u32{1}",
    );
    f.write(
        "macros/src/lib.rs",
        r#"
extern crate proc_macro;
fn record(name:&str){
    let path=std::env::var(name).unwrap();
    let previous=std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(path,format!("{previous}x")).unwrap();
}
#[proc_macro]
pub fn value(_:proc_macro::TokenStream)->proc_macro::TokenStream{
    record("HOST_COUNTER_PATH");
    std::env::var("HOST_RUNTIME_VALUE").unwrap().parse().unwrap()
}
#[proc_macro]
pub fn empty(_:proc_macro::TokenStream)->proc_macro::TokenStream{
    record("HOST_EMPTY_COUNTER_PATH");
    proc_macro::TokenStream::new()
}
"#,
    );
    let success = |value: &str| {
        let output = f.invoke("build", value, &[]);
        support::oracle::success(&output, "macro reexport build");
        String::from_utf8(output.stderr).unwrap()
    };
    success("1");
    let unused = success("1");
    assert!(
        unused.contains("Fresh macros")
            && unused.contains("Fresh adapter")
            && unused.contains("Fresh app"),
        "{unused}"
    );
    assert!(!f.path().join("macro-count.txt").exists());
    f.write(
        "adapter/src/lib.rs",
        "pub use macros::{value,empty};mod inner;pub fn value()->u32{inner::value()}",
    );
    f.write(
        "adapter/src/inner.rs",
        "pub fn value()->u32{macros::value!()}",
    );
    success("1");
    let before = std::fs::read(f.path().join("macro-count.txt"))
        .unwrap()
        .len();
    // The host's variable is not an input, as with Cargo.
    let same = f.invoke("build", "2", &["--timings"]);
    support::oracle::success(&same, "unchanged transitive expansion");
    let same = String::from_utf8_lossy(&same.stderr);
    assert!(
        same.contains("Fresh adapter") && same.contains("Fresh app"),
        "{same}"
    );
    let same_count = std::fs::read(f.path().join("macro-count.txt"))
        .unwrap()
        .len();
    assert_eq!(same_count, before);
    // Editing a module of the adapter expands its macro again. A changed
    // input cannot expand to what it did, so the dependencies are read once.
    let count = || {
        std::fs::read(f.path().join("macro-count.txt"))
            .unwrap()
            .len()
    };
    let printed = |step: &str, expected: &[u8]| {
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, step);
        assert_eq!(output.stdout, expected, "{step}");
    };
    f.write(
        "adapter/src/inner.rs",
        "pub fn value()->u32{macros::value!()}\n",
    );
    let rebuilt = f.invoke("build", "2", &["--timings"]);
    support::oracle::success(&rebuilt, "changed transitive expansion");
    let changed = String::from_utf8_lossy(&rebuilt.stderr);
    assert!(
        changed.contains("Compiling app")
            && !changed.contains("Fresh app")
            && !changed.contains("deferred dependency IR"),
        "{changed}"
    );
    assert_eq!(count(), same_count + 1);
    printed("changed transitive expansion", b"2\n");

    // A variable the adapter reads makes it stale without changing an input.
    // Its root and dependencies are unchanged too, so it defers loading
    // their IR until the expansion turns out to differ.
    f.write(
        "adapter/src/inner.rs",
        "pub fn value()->u32{let _=env!(\"HOST_RUNTIME_VALUE\");macros::value!()}\n",
    );
    success("2");
    assert_eq!(count(), same_count + 2);
    let rebuilt = f.invoke("build", "3", &["--timings"]);
    support::oracle::success(&rebuilt, "changed expansion of unchanged inputs");
    let changed = String::from_utf8_lossy(&rebuilt.stderr);
    assert!(
        changed.contains("Compiling app") && changed.contains("deferred dependency IR"),
        "{changed}"
    );
    assert_eq!(
        count(),
        same_count + 3,
        "loading deferred IR must not repeat macro effects"
    );
    printed("changed expansion of unchanged inputs", b"3\n");
    let same_count = same_count + 2;

    // Changing dependency metadata must disable the deferred path even when
    // the dependency's own semantic identity and source snapshot still match.
    let directory = f.path().join("target/flux/debug/deps");
    let wrapper = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("macros-")
                && path.extension().is_some_and(|ext| ext == "flib")
        })
        .unwrap();
    let saved = std::fs::read(&wrapper).unwrap();
    let mut archive = flux_cli::flib::Archive::decode(&saved).unwrap();
    let compiler = flux_hir::flib::digest(&std::fs::read(env!("CARGO_BIN_EXE_fluxc")).unwrap());
    let mut metadata = flux_cli::flib::Metadata::decode(&archive.metadata, compiler).unwrap();
    metadata
        .sections
        .iter_mut()
        .find(|part| part.tag == 8)
        .unwrap()
        .bytes
        .clear();
    archive.metadata = metadata.encode().unwrap();
    std::fs::write(&wrapper, archive.encode().unwrap()).unwrap();
    let malformed = f.invoke("build", "4", &["--timings"]);
    std::fs::write(&wrapper, saved).unwrap();
    let diagnostics = String::from_utf8_lossy(&malformed.stderr);
    assert!(
        !malformed.status.success()
            && diagnostics.contains("macros-")
            && diagnostics.contains("truncated metadata"),
        "{diagnostics}"
    );
    assert_eq!(
        std::fs::read(f.path().join("macro-count.txt"))
            .unwrap()
            .len(),
        same_count + 1
    );

    f.write(
        "app/src/main.rs",
        "adapter::empty!();fn main(){println!(\"{}\",adapter::value());}",
    );
    success("2");
    let before = std::fs::read(f.path().join("empty-count.txt"))
        .unwrap()
        .len();
    let empty = success("2");
    assert!(empty.contains("Fresh app"), "{empty}");
    assert_eq!(
        std::fs::read(f.path().join("empty-count.txt"))
            .unwrap()
            .len(),
        before
    );
    f.write(
        "macros/src/lib.rs",
        "extern crate proc_macro; use proc_macro::TokenStream;
         #[proc_macro] pub fn value(_: TokenStream) -> TokenStream { \"3\".parse().unwrap() }
         #[proc_macro] pub fn empty(_: TokenStream) -> TokenStream { TokenStream::new() }",
    );
    let rebuilt = success("2");
    assert!(
        rebuilt.contains("Compiling macros") && !rebuilt.contains("Fresh macros"),
        "{rebuilt}"
    );
    let output = Command::new(f.path().join("target/flux/debug/app"))
        .output()
        .unwrap();
    support::oracle::success(&output, "changed macro wrapper");
    assert_eq!(output.stdout, b"3\n");
}

#[test]
fn rustc_macro_hosts_track_native_libraries_and_edits_during_compilation() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='macros'}\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", macros::value!()); }\n",
    );
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write("macros/value.c", "int native_value(void) { return 1; }\n");
    f.write(
        "macros/build.rs",
        r#"
use std::process::Command;
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let object = format!("{out}/value.o");
    let archive = format!("{out}/libvalue.a");
    assert!(Command::new("cc").args(["-c", "value.c", "-o", &object]).status().unwrap().success());
    let _ = std::fs::remove_file(&archive);
    assert!(Command::new("ar").args(["crs", &archive, &object]).status().unwrap().success());
    println!("cargo::rerun-if-changed=value.c");
    println!("cargo::rustc-link-search=native={out}");
    println!("cargo::rustc-link-lib=static=value");
}
"#,
    );
    let source = r#"
unsafe extern "C" { fn native_value() -> i32; }
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let value = 1 * unsafe { native_value() };
    format!("{value}i32").parse().unwrap()
}
"#;
    f.write("macros/src/lib.rs", source);
    // Stands for an editor that saves the macro just after rustc read it.
    f.write(
        "rustc",
        "#!/bin/sh\nrustc \"$@\"\nstatus=$?\ncase \"$*\" in *macros/src/lib.rs*)\n\
         if [ -f \"$EDITED_SOURCE\" ]; then sleep 1; mv \"$EDITED_SOURCE\" \"$MACRO_SOURCE\"; touch \"$MACRO_SOURCE\"; fi;;\nesac\nexit $status\n",
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        f.path().join("rustc"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let build = |expected: &str| {
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--macro-host-compiler",
                    "rustc",
                    "--manifest-path",
                ])
                .arg(f.path().join("Cargo.toml"))
                .env("RUSTC", f.path().join("rustc"))
                .env("EDITED_SOURCE", f.path().join("edited.rs"))
                .env("MACRO_SOURCE", f.path().join("macros/src/lib.rs")),
            f.path(),
            "rustc-macro-inputs",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "rustc macro build");
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    };
    build("1\n");
    f.write("macros/value.c", "int native_value(void) { return 2; }\n");
    build("2\n");

    f.write("macros/src/lib.rs", &source.replace("1 * ", "10 * "));
    f.write("edited.rs", &source.replace("1 * ", "30 * "));
    build("20\n");
    build("60\n");
}

#[test]
fn rustc_macro_consumer_reuses_only_expansions_without_tracked_inputs() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','macros']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='../macros'}\n");
    f.write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\n");
    f.write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", macros::value!()); }\n",
    );
    let source = r#"
#![feature(proc_macro_tracked_path)]
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let path = std::env::current_dir().unwrap().join("value.txt");
    let value = std::fs::read_to_string(path).unwrap();
    format!("{value}").parse().unwrap()
}
"#;
    f.write("macros/src/lib.rs", source);
    f.write("value.txt", "10");
    let build = |expected: &str, fresh| {
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([
                    "build",
                    "--offline",
                    "--macro-host-compiler",
                    "rustc",
                    "--manifest-path",
                ])
                .arg(f.path().join("Cargo.toml"))
                .env("RUSTC_BOOTSTRAP", "macros"),
            f.path(),
            "rustc-macro-freshness",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "rustc macro consumer build");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains("Fresh app"), fresh, "{stderr}");
        let output = Command::new(f.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "rustc macro consumer");
        assert_eq!(output.stdout, expected.as_bytes());
    };

    build("10\n", false);
    build("10\n", true);
    f.write("value.txt", "20");
    build("10\n", true);

    let tracked = source.replace(
        "let value = std::fs::read_to_string(path).unwrap();",
        "proc_macro::tracked::path(&path); let value = std::fs::read_to_string(path).unwrap();",
    );
    f.write("macros/src/lib.rs", &tracked);
    build("20\n", false);
    build("20\n", false);
    f.write("value.txt", "30");
    build("30\n", false);
}

#[test]
fn build_scripts_overlap_when_the_normal_dependency_has_no_links_metadata() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("helper/src/lib.rs", "pub fn answer() -> u32 { 42 }");
    f.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='../helper'}\n",
    );
    f.write(
        "app/src/main.rs",
        "fn main() { assert_eq!(helper::answer(), 42); }",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    let script = r#"
fn main() {
    use std::time::{Duration, Instant};

    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let workspace = dir.parent().unwrap();
    std::fs::write(workspace.join("OWN.started"), "").unwrap();

    let start = Instant::now();
    while !workspace.join("OTHER.started").exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "the peer script did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
}
"#;
    for (own, other) in [("app", "helper"), ("helper", "app")] {
        f.write(
            &format!("{own}/build.rs"),
            &script
                .replace("OWN.started", &format!("{own}.started"))
                .replace("OTHER.started", &format!("{other}.started")),
        );
    }
    let output = f.invoke("build", "", &["-j2"]);
    support::oracle::success(&output, "independent build scripts");
    assert!(f.path().join("app.started").exists());
    assert!(f.path().join("helper.started").exists());
}
