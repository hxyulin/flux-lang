//! Explicitly staged built-ins match the source path in fresh compiler processes.

mod flib_support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use flux_cli::flib::executable::{CheckMethod, ExecutableIdentity};
use flux_hir::flib::{Decode, Decoder, Encode, Encoder};
use flux_intern::Symbol;

#[path = "../../../tests/support/scratch.rs"]
mod scratch;
use scratch::Scratch;

struct Staged {
    scratch: Scratch,
    executable: PathBuf,
    suite: PathBuf,
}

impl Staged {
    fn new(native: bool) -> Self {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let scratch = Scratch::new(repository.join("out/builtins-suite-tests"));
        let executable = scratch.path().join("flux");
        std::fs::copy(env!("CARGO_BIN_EXE_fluxc"), &executable).unwrap();
        let suite = executable.with_file_name("flux-builtins.flib");
        let staged = Self {
            scratch,
            executable,
            suite,
        };
        let mut command = staged.command();
        command.arg("build-builtins");
        if native {
            command.arg("--native-object");
        }
        success(&flib_support::run(&mut command, "stage-builtins"));
        assert!(staged.suite.is_file());
        let before = std::fs::metadata(&staged.suite).unwrap();
        let contents = std::fs::read(&staged.suite).unwrap();
        let mut repeated = staged.command();
        repeated.arg("build-builtins");
        if native {
            repeated.arg("--native-object");
        }
        success(&flib_support::run(&mut repeated, "repeat-stage-builtins"));
        let after = std::fs::metadata(&staged.suite).unwrap();
        assert_eq!(
            after.modified().unwrap(),
            before.modified().unwrap(),
            "unchanged staging must preserve the suite mtime"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                after.ino(),
                before.ino(),
                "unchanged staging must preserve the suite inode"
            );
        }
        assert_eq!(std::fs::read(&staged.suite).unwrap(), contents);

        staged
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .current_dir(self.scratch.path())
            .env_remove("FLUX_BUILTINS_SOURCE")
            .env_remove("FLUX_BUILTINS_MIR_ONLY")
            .env("FLUX_BUILTINS_TRACE", "1");
        command
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.scratch.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn compiler(&self, source: bool, command: &str, file: &Path) -> Output {
        let mut process = self.command();
        process.arg(command).arg(file);
        if source {
            process.env("FLUX_BUILTINS_SOURCE", "1");
        }
        flib_support::run(&mut process, command)
    }
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn without_trace(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| !line.starts_with("flux builtins:"))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn normalize_runtime(output: &[u8]) -> String {
    let mut output = String::from_utf8(output.to_vec()).unwrap();
    // Each fresh process reports its own thread ID. Keep the panic's exact
    // message and source path, line and column while removing that identity.
    if let Some(start) = output.find("thread 'main' (") {
        let start = start + "thread 'main' (".len();
        if let Some(length) = output[start..].find(')') {
            assert!(
                output[start..start + length]
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            );
            output.replace_range(start..start + length, "thread-id");
        }
    }
    output
}

fn trace(output: &Output, expected: &str) {
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(expected),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn unwind_suite_native_object_and_mir_match_sources() {
    let staged = Staged::new(true);
    let suite_path = staged
        .executable
        .with_file_name("flux-builtins-unwind.flib");
    let file = staged.write(
        "unwind.rs",
        r#"
struct Cleanup;
impl Drop for Cleanup {fn drop(&mut self){assert!(std::thread::panicking());println!("cleanup");}}
fn fail<T>(_:T){let _value=Cleanup;std::panic::panic_any(String::from("owned panic"));}
fn main(){
    assert!(cfg!(panic="unwind"));
    std::panic::set_hook(Box::new(|_|{}));
    let cell=std::cell::RefCell::new(7u32);
    let projected=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
        let _:std::cell::Ref<'_,u32>=std::cell::Ref::map(cell.borrow(),|_|panic!("projection"));
    }));
    assert!(projected.is_err());assert!(cell.try_borrow_mut().is_ok());
    let value=std::panic::catch_unwind(||fail(42u32)).unwrap_err();
    assert_eq!(*value.downcast::<String>().unwrap(),"owned panic");
    let result=std::thread::spawn(||std::panic::panic_any(19usize)).join().unwrap_err();
    assert_eq!(*result.downcast::<usize>().unwrap(),19);
    println!("caught");
}
"#,
    );
    for optimized in [false, true] {
        let mut stage = staged.command();
        stage.args(["build-builtins", "--native-object", "-C", "panic=unwind"]);
        if optimized {
            stage.arg("-O");
        }
        success(&flib_support::run(&mut stage, "stage-unwind-builtins"));
        let (suite, _) = flux_cli::builtins::load(&suite_path, &staged.executable)
            .unwrap()
            .unwrap();
        assert_eq!(suite.mir.panic_strategy, flux_mir::PanicStrategy::Unwind);
        assert!(suite.object.is_some());
        for (label, source, mir_only) in [
            ("source", true, false),
            ("suite", false, false),
            ("mir", false, true),
        ] {
            let binary = staged
                .scratch
                .path()
                .join(format!("unwind-{optimized}-{label}"));
            let mut build = staged.command();
            build
                .arg("build")
                .arg(&file)
                .arg("-o")
                .arg(&binary)
                .args(["-C", "panic=unwind"]);
            if optimized {
                build.arg("-O");
            }
            if source {
                build.env("FLUX_BUILTINS_SOURCE", "1");
            }
            if mir_only {
                build.env("FLUX_BUILTINS_MIR_ONLY", "1");
            }
            let output = flib_support::run(&mut build, "build-unwind-suite");
            success(&output);
            trace(
                &output,
                if source {
                    "source (forced)"
                } else {
                    "flux builtins: suite"
                },
            );
            let output = flib_support::run(&mut Command::new(binary), "run-unwind-suite");
            success(&output);
            assert_eq!(output.stdout, b"cleanup\ncaught\n");
            assert!(
                output.stderr.is_empty(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    let library = staged.write(
        "dependency.rs",
        r#"
struct Cleanup;
impl Drop for Cleanup {fn drop(&mut self){println!("artifact cleanup");}}
#[inline(never)] fn fail_inner(){let _guard=Cleanup;panic!("artifact payload");}
pub fn fail<T>(_:T){fail_inner();}
"#,
    );
    for strategy in ["abort", "unwind"] {
        let artifact = staged
            .scratch
            .path()
            .join(format!("dependency-{strategy}.flib"));
        let mut build = staged.command();
        build
            .arg("build")
            .arg(&library)
            .args([
                "--crate-type",
                "lib",
                "--crate-name",
                "dependency",
                "-O",
                "-C",
            ])
            .arg(format!("panic={strategy}"))
            .arg("-o")
            .arg(artifact);
        success(&flib_support::run(&mut build, "build-strategy-artifact"));
    }
    std::fs::remove_file(&library).unwrap();
    let consumer = staged.write(
        "consumer.rs",
        r#"
fn main(){
    #[cfg(panic="unwind")] {
        std::panic::set_hook(Box::new(|_|{}));
        let error=std::panic::catch_unwind(||dependency::fail(17u32)).unwrap_err();
        assert_eq!(*error.downcast_ref::<&str>().unwrap(),"artifact payload");
    }
    println!("artifact passed");
}
"#,
    );
    for artifact_strategy in ["abort", "unwind"] {
        for strategy in ["abort", "unwind"] {
            let binary = staged
                .scratch
                .path()
                .join(format!("artifact-{artifact_strategy}-{strategy}"));
            let artifact = staged
                .scratch
                .path()
                .join(format!("dependency-{artifact_strategy}.flib"));
            let mut build = staged.command();
            build
                .arg("build")
                .arg(&consumer)
                .args(["-O", "--extern"])
                .arg(format!("dependency={}", artifact.display()))
                .args(["-C"])
                .arg(format!("panic={strategy}"))
                .arg("-o")
                .arg(&binary);
            let output = flib_support::run(&mut build, "load-strategy-artifact");
            if artifact_strategy == strategy {
                success(&output);
                let output = flib_support::run(&mut Command::new(binary), "run-strategy-artifact");
                success(&output);
                assert_eq!(
                    output.stdout,
                    if strategy == "unwind" {
                        &b"artifact cleanup\nartifact passed\n"[..]
                    } else {
                        &b"artifact passed\n"[..]
                    }
                );
            } else {
                assert!(!output.status.success());
                assert!(!binary.exists());
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("panic strategy mismatch"),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }
    // One driver process switches to abort for host compilation, then restores
    // its unwind target suite before loading dependency state and checking cfg.
    let manifest = staged.write("Cargo.toml", "[workspace]\n[package]\nname='staged-app'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='staged-app'\npath='package.rs'\n[profile.dev]\npanic='unwind'\n");
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='staged-app'\nversion='0.1.0'\n",
    );
    staged.write("build.rs", r#"fn main(){println!("cargo:rustc-env=TARGET_PANIC={}",std::env::var("CARGO_CFG_PANIC").unwrap());}"#);
    staged.write("package.rs", r#"fn main(){assert!(cfg!(panic="unwind"));assert_eq!(env!("TARGET_PANIC"),"unwind");std::panic::set_hook(Box::new(|_|{}));assert!(std::panic::catch_unwind(||panic!("staged package")).is_err());println!("staged package passed");}"#);
    let mut build = staged.command();
    build
        .args([
            "package-driver",
            "build",
            "--offline",
            "--macro-host-compiler",
            "flux",
            "-j2",
            "--manifest-path",
        ])
        .arg(manifest);
    let output = flib_support::run(&mut build, "build-staged-unwind-package");
    success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("flux-builtins-unwind.flib"));
    let output = flib_support::run(
        &mut Command::new(staged.scratch.path().join("target/flux/debug/staged-app")),
        "run-staged-unwind-package",
    );
    success(&output);
    assert_eq!(output.stdout, b"staged package passed\n");
    // A valid abort suite stored at the unwind path must fail before compilation.
    std::fs::copy(&staged.suite, &suite_path).unwrap();
    let mut build = staged.command();
    build.arg("build").arg(&file).args(["-C", "panic=unwind"]);
    let output = flib_support::run(&mut build, "reject-wrong-strategy-suite");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("built-in panic strategy mismatch"));
}

#[test]
fn staged_metadata_native_object_and_mir_match_source_compilation() {
    let staged = Staged::new(true);
    let (suite, method) = flux_cli::builtins::load(&staged.suite, &staged.executable)
        .unwrap()
        .unwrap();
    assert_eq!(method, CheckMethod::Stat);
    assert!(suite.items.has_artifact_builtins());
    let unwinder: std::collections::HashSet<_> = suite
        .items
        .functions
        .iter()
        .filter(|(_, function)| {
            matches!(
                function.name.as_str(),
                "_Unwind_RaiseException" | "_Unwind_DeleteException" | "__gxx_personality_v0"
            )
        })
        .map(|(id, _)| id)
        .collect();
    assert_eq!(unwinder.len(), 3);
    for body in suite
        .mir
        .bodies
        .iter()
        .map(|(_, body)| body)
        .chain(suite.mir.closures.values())
    {
        for block in body.blocks.values() {
            if let flux_mir::TerminatorKind::Call { func, .. } = block.terminator.kind {
                assert!(
                    !unwinder.contains(&func),
                    "abort builtins must not call the platform unwinder"
                );
            }
        }
    }
    assert!(
        suite
            .object
            .as_ref()
            .is_some_and(|object| !object.is_empty())
    );
    assert!(
        suite
            .db
            .files()
            .all(|(_, file)| file.parse.tree().text().is_empty())
    );
    for (id, function) in suite.items.functions.iter() {
        assert_eq!(suite.mir.bodies.get(id).is_some(), function.has_body);
    }
    for (id, konst) in suite.items.consts.iter() {
        assert_eq!(suite.mir.consts.get(id).is_some(), konst.has_body);
    }
    let mut db = suite.db.fork();
    let root = db.add("validate.rs", "");
    let hir = flux_hir::lower_source_on(
        &mut db,
        (*suite.items).clone(),
        root,
        Symbol::intern("validation"),
        Vec::new(),
    );
    let errors = flux_mir::validate::validate_file(&hir, &suite.sigs, &suite.mir);
    assert!(errors.is_empty(), "{}", errors.join("\n"));

    let programs = [
        (
            "behavior",
            r#"
const N: usize = 3u32.count_ones() as usize + 1;
trait Read { fn read(&self) -> u32; }
struct Packet<const M: usize>([u8; M]);
impl<const M: usize> Read for Packet<M> { fn read(&self) -> u32 { self.0.len() as u32 } }
fn identity<const M: usize>(value: [u8; M]) -> [u8; M] { value }
#[track_caller]
fn caller_line() -> u32 { std::panic::Location::caller().line() }
fn main() {
    let packet = Packet(identity([1u8; N]));
    let reader: &dyn Read = &packet;
    println!("{} {}", reader.read(), caller_line());
}
"#,
            None,
        ),
        (
            "panic",
            r#"
#[track_caller]
fn fail() { panic!("staged built-in panic"); }
fn main() { fail(); }
"#,
            Some("staged built-in panic"),
        ),
        // A debug build takes the suite's functions with the small ones
        // inlined. They behave as the sources do, where code is tracked to
        // its caller, where an `impl` is found through a bound, and in
        // constants.
        (
            "inlined",
            include_str!("../../../tests/run/inlined_library_calls.rs"),
            Some("inlined.rs:118:"),
        ),
        (
            "default-impls",
            include_str!("../../../tests/run/std_path_trait_impls.rs"),
            None,
        ),
        (
            "constants",
            include_str!("../../../tests/run/std_const_api.rs"),
            None,
        ),
    ];
    for (name, text, panic) in programs {
        let file = staged.write(&format!("{name}.rs"), text);
        for optimized in [false, true] {
            let mut expected: Option<Output> = None;
            for (label, source, mir_only) in [
                ("source", true, false),
                ("suite", false, false),
                ("mir-only", false, true),
            ] {
                let executable = staged
                    .scratch
                    .path()
                    .join(format!("{name}-{optimized}-{label}"));
                let mut command = staged.command();
                command.arg("build").arg(&file).arg("-o").arg(&executable);
                if source {
                    command.env("FLUX_BUILTINS_SOURCE", "1");
                }
                if mir_only {
                    command.env("FLUX_BUILTINS_MIR_ONLY", "1");
                }
                if optimized {
                    command.arg("-O");
                }
                let built = flib_support::run(&mut command, "build-suite-program");
                success(&built);
                trace(
                    &built,
                    if source {
                        "source (forced)"
                    } else {
                        "flux builtins: suite"
                    },
                );
                let actual = flib_support::run(&mut Command::new(executable), "run-suite-program");
                if let Some(expected) = &expected {
                    assert_eq!(&actual.stdout, &expected.stdout);
                    assert_eq!(
                        normalize_runtime(&actual.stderr),
                        normalize_runtime(&expected.stderr)
                    );
                    assert_eq!(actual.status.code(), expected.status.code());
                } else {
                    if let Some(message) = panic {
                        assert!(!actual.status.success());
                        assert!(String::from_utf8_lossy(&actual.stderr).contains(message));
                    } else {
                        success(&actual);
                    }
                    expected = Some(actual);
                }
            }
        }
        let source = staged.compiler(true, "mir", &file);
        let loaded = staged.compiler(false, "mir", &file);
        success(&source);
        success(&loaded);
        assert_eq!(source.stdout, loaded.stdout);
        assert_eq!(without_trace(&source.stderr), without_trace(&loaded.stderr));
    }
    let invalid = staged.write("invalid.rs", "fn main() { let value: u32 = true; }");
    let source = staged.compiler(true, "mir", &invalid);
    let loaded = staged.compiler(false, "mir", &invalid);
    assert!(!source.status.success());
    assert!(!loaded.status.success());
    assert!(String::from_utf8_lossy(&source.stderr).contains("mismatched types"));
    assert_eq!(source.stdout, loaded.stdout);
    assert_eq!(without_trace(&source.stderr), without_trace(&loaded.stderr));
}

#[test]
fn fresh_package_build_defers_builtin_decoding() {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return;
    }
    let staged = Staged::new(true);
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\n[package]\nname='warm'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='warm'\npath='main.rs'\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='warm'\nversion='0.1.0'\n",
    );
    staged.write("main.rs", "fn main() { println!(\"first\"); }\n");
    let build = |label| {
        let mut command = staged.command();
        command
            .args([
                "package-driver",
                "build",
                "--offline",
                "-j1",
                "--manifest-path",
            ])
            .arg(&manifest);
        flib_support::run(&mut command, label)
    };

    let initial = build("warm-suite-initial");
    success(&initial);
    trace(&initial, "phase=mir-and-values");
    let fresh = build("warm-suite-fresh");
    success(&fresh);
    trace(&fresh, "Fresh warm");
    let stderr = String::from_utf8_lossy(&fresh.stderr);
    assert!(!stderr.contains("phase=hir-and-sources"), "{stderr}");
    assert!(!stderr.contains("phase=mir-and-values"), "{stderr}");

    staged.write("main.rs", "fn main() { println!(\"edited\"); }\n");
    let edit = build("warm-suite-edit");
    success(&edit);
    trace(&edit, "phase=mir-and-values");
    let executable = staged.scratch.path().join("target/flux/debug/warm");
    let output = flib_support::run(&mut Command::new(executable), "warm-suite-execute");
    success(&output);
    assert_eq!(output.stdout, b"edited\n");

    let bytes = std::fs::read(&staged.suite).unwrap();
    let mut archive = flux_cli::flib::Archive::decode(&bytes).unwrap();
    *archive.metadata.last_mut().unwrap() ^= 1;
    std::fs::write(&staged.suite, archive.encode().unwrap()).unwrap();
    let corrupt = build("warm-suite-corrupt");
    assert!(!corrupt.status.success());
    trace(&corrupt, "checksum mismatch");
}

/// The second request knows which files to look at. It finds an edit before
/// the checks end, and only then decodes the suite beside them.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn an_edit_decodes_the_suite_beside_the_checks() {
    const AHEAD: &str = "used built-ins loaded ahead for ";
    let staged = Staged::new(true);
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\nexclude=['helper']\n[package]\nname='ahead'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='ahead'\npath='main.rs'\n[dependencies]\nhelper={path='helper'}\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='ahead'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    std::fs::create_dir(staged.scratch.path().join("helper")).unwrap();
    staged.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n",
    );
    let helper = |value: u32| {
        staged.write(
            "helper/lib.rs",
            &format!("pub fn value<T: From<u8>>() -> (T, u32) {{ (T::from(1), {value}) }}\n"),
        );
    };
    let main = |value: u32| {
        staged.write(
            "main.rs",
            &format!("fn main() {{ println!(\"{{:?}} {value}\", helper::value::<u64>()); }}\n"),
        );
    };
    let request = |command: &str, jobs: &str, label| {
        let mut process = staged.command();
        process
            .args(["package-driver", command, "--offline", "--timings", jobs])
            .arg("--manifest-path")
            .arg(&manifest)
            // A test compiler verifies every dependency body otherwise.
            .env("FLUX_DEFER_DEPENDENCY_MIR", "1");
        let output = flib_support::run(&mut process, label);
        success(&output);
        String::from_utf8(output.stderr).unwrap()
    };
    let run = |expected: &str| {
        let executable = staged.scratch.path().join("target/flux/debug/ahead");
        let output = flib_support::run(&mut Command::new(executable), "ahead-execute");
        success(&output);
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    };
    helper(2);
    main(3);
    // In a clean build, the first crate that compiles takes the libraries.
    let clean = request("build", "-j8", "ahead-clean");
    assert!(clean.contains(&format!("{AHEAD}helper")), "{clean}");
    request("check", "-j8", "ahead-first-check");
    run("(1, 2) 3\n");
    // Archives are only read ahead once they have settled.
    std::thread::sleep(Duration::from_millis(2100));

    let fresh = request("build", "-j8", "ahead-fresh");
    assert!(!fresh.contains("phase=deferred-read"), "{fresh}");
    main(4);
    let edited = request("check", "-j8", "ahead-check");
    assert!(edited.contains(&format!("{AHEAD}ahead")), "{edited}");
    let edited = request("build", "-j8", "ahead-edit");
    assert!(edited.contains(&format!("{AHEAD}ahead")), "{edited}");
    run("(1, 2) 4\n");

    // The library that was read ahead is replaced before the executable
    // compiles.
    helper(5);
    let edited = request("build", "-j8", "ahead-library");
    assert!(edited.contains(&format!("{AHEAD}helper")), "{edited}");
    run("(1, 5) 4\n");
    helper(6);
    main(6);
    request("build", "-j8", "ahead-both");
    run("(1, 6) 6\n");

    main(7);
    let serial = request("build", "-j1", "ahead-serial");
    assert!(!serial.contains(AHEAD), "{serial}");
    run("(1, 6) 7\n");
    let fresh = request("build", "-j8", "ahead-unchanged");
    assert!(!fresh.contains("phase=deferred-read"), "{fresh}");
}

/// The dependencies of an edited library load beside the checks of the other
/// crates. The job takes them only if no dependency was replaced meanwhile.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn an_edit_loads_the_dependencies_beside_the_checks() {
    const AHEAD: &str = "used dependencies loaded ahead for ";
    let staged = Staged::new(true);
    let package = |name: &str, dependency: &str| {
        let dependencies = match dependency {
            "" => String::new(),
            name => format!("[dependencies]\n{name}={{path='../{name}'}}\n"),
        };
        std::fs::create_dir(staged.scratch.path().join(name)).unwrap();
        staged.write(
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n{dependencies}"
            ),
        );
    };
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\nexclude=['base','middle']\n[package]\nname='top'\nversion='0.1.0'\nedition='2024'\n[[bin]]\nname='top'\npath='main.rs'\n[dependencies]\nmiddle={path='middle'}\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='base'\nversion='0.1.0'\n[[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['base']\n[[package]]\nname='top'\nversion='0.1.0'\ndependencies=['middle']\n",
    );
    package("base", "");
    package("middle", "base");
    let base = |value: u32| {
        staged.write(
            "base/lib.rs",
            &format!("pub struct Wide<T>(pub T, pub u32);\npub fn wide<T>(x: T) -> Wide<T> {{ Wide(x, {value}) }}\n"),
        );
    };
    let middle = |value: u32| {
        staged.write(
            "middle/lib.rs",
            &format!("pub fn value<T: Copy>(x: T) -> (T, u32, u32) {{ let w = base::wide(x); (w.0, w.1, {value}) }}\n"),
        );
    };
    staged.write(
        "main.rs",
        "fn main() { println!(\"{:?}\", middle::value(1u8)); }\n",
    );
    let request = |command: &str| {
        let mut process = staged.command();
        process
            .args(["package-driver", command, "--offline", "--timings", "-j8"])
            .arg("--manifest-path")
            .arg(&manifest)
            .env("FLUX_DEFER_DEPENDENCY_MIR", "1");
        let output = flib_support::run(&mut process, "dependencies-ahead");
        success(&output);
        String::from_utf8(output.stderr).unwrap()
    };
    let build = |expected: &str| {
        let messages = request("build");
        let executable = staged.scratch.path().join("target/flux/debug/top");
        let output = flib_support::run(&mut Command::new(executable), "dependencies-ahead-run");
        success(&output);
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
        messages
    };
    base(2);
    middle(3);
    build("(1, 2, 3)\n");
    request("check");
    // Archives are only read ahead once they have settled.
    std::thread::sleep(Duration::from_millis(2100));

    // The edit has to be found before the checks begin, which a busy machine
    // can delay.
    let taken = |messages: &str| messages.contains(&format!("{AHEAD}middle"));
    let builds: Vec<_> = (4..8)
        .map(|value| {
            middle(value);
            taken(&build(&format!("(1, 2, {value})\n")))
        })
        .collect();
    assert!(builds.contains(&true), "{builds:?}");
    let checks: Vec<_> = (8..12)
        .map(|value| {
            middle(value);
            taken(&request("check"))
        })
        .collect();
    // The first one leaves `middle` an archive beside that of the build.
    assert!(checks[1..].contains(&true), "{checks:?}");
    build("(1, 2, 11)\n");

    // A dependency that is stale too is replaced after its archive loaded.
    for value in 12..15 {
        base(value);
        middle(value);
        let messages = build(&format!("(1, {value}, {value})\n"));
        assert!(!taken(&messages), "{messages}");
    }
    base(15);
    build("(1, 15, 14)\n");
}

#[test]
#[cfg(unix)]
fn fresh_package_build_leaves_the_suite_unread() {
    let staged = Staged::new(false);
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\n[package]\nname='unread'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='unread'\nversion='0.1.0'\n",
    );
    let build = |source: &str, label| {
        staged.write("lib.rs", source);
        let mut command = staged.command();
        command
            .args(["package-driver", "build", "--offline", "--manifest-path"])
            .arg(&manifest);
        let output = flib_support::run(&mut command, label);
        success(&output);
        trace(&output, "checksum=Stat");
        String::from_utf8(output.stderr).unwrap()
    };
    let first = build("pub fn value() -> u32 { 1 }\n", "unread-suite-first");
    assert!(first.contains("phase=deferred-read"), "{first}");
    let fresh = build("pub fn value() -> u32 { 1 }\n", "unread-suite-fresh");
    assert!(fresh.contains("Fresh unread"), "{fresh}");
    assert!(!fresh.contains("phase=deferred-read"), "{fresh}");
    let edited = build("pub fn value() -> u32 { 2 }\n", "unread-suite-edit");
    assert!(edited.contains("phase=deferred-read"), "{edited}");
}

/// The staged object defines the built-in functions of a build script, so the
/// script's own object must leave them out.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_build_script_links_the_object_of_the_suite() {
    let staged = Staged::new(true);
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\n[package]\nname='scripted'\nversion='0.1.0'\nedition='2024'\nbuild='build.rs'\n[[bin]]\nname='scripted'\npath='main.rs'\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='scripted'\nversion='0.1.0'\n",
    );
    staged.write(
        "build.rs",
        "fn main() { println!(\"cargo::rustc-env=SCRIPTED={}\", [20, 22].iter().sum::<u32>()); }\n",
    );
    staged.write(
        "main.rs",
        "fn main() { println!(\"{}\", env!(\"SCRIPTED\")); }\n",
    );
    let mut build = staged.command();
    build
        .args(["package-driver", "build", "--offline", "--manifest-path"])
        .arg(&manifest);
    success(&flib_support::run(&mut build, "script-on-object"));
    let executable = staged.scratch.path().join("target/flux/debug/scripted");
    let output = flib_support::run(&mut Command::new(executable), "script-on-object-run");
    success(&output);
    assert_eq!(output.stdout, b"42\n");
}

/// Tests unwind, so a staged unwinding suite also serves the examples.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn documentation_tests_run_on_a_staged_unwind_suite() {
    let staged = Staged::new(false);
    let mut stage = staged.command();
    stage.args(["build-builtins", "-C", "panic=unwind"]);
    success(&flib_support::run(&mut stage, "stage-unwind-for-docs"));
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\n[package]\nname='documented'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='documented'\nversion='0.1.0'\n",
    );
    staged.write(
        "lib.rs",
        r#"/// ```
/// assert_eq!(documented::twice(2), 4);
/// ```
/// ```should_panic
/// assert_eq!(documented::twice(2), 5);
/// ```
pub fn twice(value: u32) -> u32 { value * 2 }
"#,
    );
    let mut command = staged.command();
    command
        .args(["package-driver", "test", "--offline", "--manifest-path"])
        .arg(&manifest);
    let output = flib_support::run(&mut command, "documentation-on-suite");
    success(&output);
    trace(&output, "flux-builtins-unwind.flib");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("doctest result: 2 passed; 0 failed; 0 ignored"),
        "{stdout}"
    );
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64", not(debug_assertions)))]
fn managed_library_uses_shared_builtin_templates() {
    let staged = Staged::new(true);
    let manifest = staged.write(
        "Cargo.toml",
        "[workspace]\nexclude=['helper']\n[package]\nname='shared-templates'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n[[bin]]\nname='shared-templates'\npath='main.rs'\n[dependencies]\nhelper={path='helper'}\n",
    );
    staged.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='helper'\nversion='0.1.0'\n[[package]]\nname='shared-templates'\nversion='0.1.0'\ndependencies=['helper']\n",
    );
    std::fs::create_dir(staged.scratch.path().join("helper")).unwrap();
    staged.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n[lib]\npath='lib.rs'\n",
    );
    staged.write(
        "helper/lib.rs",
        "pub fn identity<T>(value: T) -> T { value }\n",
    );
    let library = |bias| {
        staged.write(
            "lib.rs",
            &format!(
                "const BIAS: u32 = {bias}u32.rotate_left(8).rotate_right(8);\npub fn sum(values: &[u32]) -> u32 {{ values.iter().map(|&x| helper::identity(x) + BIAS).sum() }}\n"
            ),
        );
    };
    library(3);
    staged.write(
        "main.rs",
        "fn main() { println!(\"{}\", shared_templates::sum(&[1, 2, 3])); }\n",
    );
    let build = |args: &[&str], label| {
        let mut command = staged.command();
        command
            .args(["package-driver", "build", "--offline", "--manifest-path"])
            .arg(&manifest)
            .args(args);
        let output = flib_support::run(&mut command, label);
        success(&output);
        output
    };
    build(&[], "build-with-shared-builtin-templates");
    let binary = staged
        .scratch
        .path()
        .join("target/flux/debug/shared-templates");
    let run = |expected: &[u8]| {
        let output = flib_support::run(
            &mut Command::new(&binary),
            "run-with-shared-builtin-templates",
        );
        success(&output);
        assert_eq!(output.stdout, expected);
    };
    run(b"15\n");

    library(4);
    let edited = build(
        &["--lib", "--timings", "-j4"],
        "overlap-builtin-mir-and-imports",
    );
    trace(&edited, "built-ins and dependency artifact load");
    build(&[], "relink-with-shared-builtin-templates");
    run(b"18\n");
}

#[test]
fn suite_checksum_stat_cache_rechecks_a_replaced_file() {
    let staged = Staged::new(false);
    let file = staged.write("main.rs", "fn main() {}\n");
    assert!(staged.suite.with_extension("flib.stamp").is_file());
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "checksum=Stat");
    let replacement = staged.suite.with_extension("replacement");
    std::fs::copy(&staged.suite, &replacement).unwrap();
    std::fs::rename(&replacement, &staged.suite).unwrap();
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "checksum=Hash");
    // That load verified the replacement and recorded its stat fields.
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "checksum=Stat");
    let repair = flib_support::run(
        staged.command().arg("build-builtins"),
        "repair-replaced-suite-stamp",
    );
    success(&repair);
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "checksum=Stat");
    std::fs::remove_file(staged.suite.with_extension("flib.stamp")).unwrap();
    let before = std::fs::metadata(&staged.suite).unwrap();
    let repair = flib_support::run(
        staged.command().arg("build-builtins"),
        "repair-missing-suite-stamp",
    );
    success(&repair);
    assert!(staged.suite.with_extension("flib.stamp").is_file());
    assert_eq!(
        std::fs::metadata(&staged.suite)
            .unwrap()
            .modified()
            .unwrap(),
        before.modified().unwrap()
    );
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "checksum=Stat");
}

#[test]
fn executable_identity_fallback_and_suite_corruption_are_distinct() {
    let staged = Staged::new(false);
    let file = staged.write("main.rs", "fn main() {}\n");
    let original = std::fs::read(&staged.suite).unwrap();
    let modified = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&staged.executable)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let (_, method) = flux_cli::builtins::load(&staged.suite, &staged.executable)
        .unwrap()
        .unwrap();
    assert_eq!(
        method,
        CheckMethod::Hash,
        "mtime-only changes must recheck content"
    );
    // The matching hash records the executable's new stat fields, so later
    // processes skip the content hash until the executable changes again.
    let (_, method) = flux_cli::builtins::load(&staged.suite, &staged.executable)
        .unwrap()
        .unwrap();
    assert_eq!(method, CheckMethod::Stat);
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "identity=Stat");
    trace(&output, "checksum=Stat");
    std::fs::remove_file(&staged.suite).unwrap();
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "source (suite missing or compiler changed)");

    let other = staged.write("different-compiler", "different executable content");
    let mut archive = flux_cli::flib::Archive::decode(&original).unwrap();
    let mut d = Decoder::new(&archive.metadata);
    let magic = d.read(8).unwrap().to_vec();
    let version = u32::decode(&mut d).unwrap();
    ExecutableIdentity::decode(&mut d).unwrap();
    let rest = d.read(d.remaining()).unwrap().to_vec();
    let mut e = Encoder::new();
    e.write(&magic);
    version.encode(&mut e).unwrap();
    ExecutableIdentity::capture(&other)
        .unwrap()
        .encode(&mut e)
        .unwrap();
    e.write(&rest);
    archive.metadata = e.into_bytes();
    std::fs::write(&staged.suite, archive.encode().unwrap()).unwrap();
    assert!(
        flux_cli::builtins::load(&staged.suite, &staged.executable)
            .unwrap()
            .is_none()
    );
    let output = staged.compiler(false, "mir", &file);
    success(&output);
    trace(&output, "source (suite missing or compiler changed)");

    let mut archive = flux_cli::flib::Archive::decode(&original).unwrap();
    *archive.metadata.last_mut().unwrap() ^= 1;
    std::fs::write(&staged.suite, archive.encode().unwrap()).unwrap();
    let output = staged.compiler(false, "mir", &file);
    assert!(!output.status.success());
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.contains(staged.suite.to_str().unwrap()), "{errors}");
    assert!(errors.contains("checksum mismatch"), "{errors}");
    assert!(
        errors.contains("run `flux build-builtins` again"),
        "{errors}"
    );
    let source = staged.compiler(true, "mir", &file);
    success(&source);
    trace(&source, "source (forced)");
}
