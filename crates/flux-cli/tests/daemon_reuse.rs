//! `flux daemon` reuses a whole program's lowered instances across builds,
//! its executables match the ones a build without it makes, and a watching
//! daemon builds again when the sources change.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A native link request makes `app` a whole program.
fn package(root: &Path) {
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
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild='build.rs'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/build.rs"),
        "fn main() { println!(\"cargo:rustc-link-lib=framework=CoreFoundation\"); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n\
         [[package]]\nname='base'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"{} {} {}\", base::value(), base::generic(5u8), base::add_one(1)); }\n",
    )
    .unwrap();
}

/// `base` with `value`'s body and `generic`'s added constant.
fn base(root: &Path, value: &str, generic: u32) {
    std::fs::write(
        root.join("base/src/lib.rs"),
        format!(
            "pub fn value() -> u32 {{ {value} }}\n\
             pub fn add_one(x: u32) -> u32 {{ x + 1 }}\n\
             pub fn generic<T: Into<u32>>(x: T) -> u32 {{ x.into() + {generic} }}\n"
        ),
    )
    .unwrap();
}

/// A daemon on its own socket, so other tests' builds do not reach it.
struct Daemon {
    child: Child,
    socket: PathBuf,
}

impl Daemon {
    fn start(root: &Path, socket: PathBuf, watching: bool) -> Daemon {
        Self::start_with_environment(root, socket, watching, &[])
    }

    fn start_with_environment(
        root: &Path,
        socket: PathBuf,
        watching: bool,
        environment: &[(&str, &str)],
    ) -> Daemon {
        Self::start_with_compiler(
            Path::new(env!("CARGO_BIN_EXE_fluxc")),
            root,
            socket,
            watching,
            environment,
        )
    }

    fn start_with_compiler(
        compiler: &Path,
        root: &Path,
        socket: PathBuf,
        watching: bool,
        environment: &[(&str, &str)],
    ) -> Daemon {
        let mut child = Command::new(compiler)
            .args(["package-driver", "daemon"])
            .args((!watching).then_some("--no-watch"))
            .env("FLUX_DAEMON_SOCKET", &socket)
            .envs(environment.iter().copied())
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("listening"), "{line}");
        Daemon { child, socket }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[test]
fn daemon_reuses_a_native_library_across_root_unit_edits() {
    use object::{Object, ObjectSymbol};

    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-root-split"));
    let root = scratch.path();
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/src/lib.rs"),
        "pub fn value() -> u32 { let v = vec![1u32, 3, 7]; v.iter().map(|v| v * 2).sum() }\n",
    )
    .unwrap();
    let staged = support::scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/native-root-split-test"),
    );
    let compiler = staged.path().join("fluxc");
    let client = staged.path().join("flux");
    std::fs::copy(env!("CARGO_BIN_EXE_fluxc"), &compiler).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_flux"), &client).unwrap();
    let selected = Command::new(&compiler)
        .arg("build-builtins")
        .env_remove("FLUX_BUILTINS_SOURCE")
        .output()
        .unwrap();
    support::oracle::success(&selected, "stage built-ins for native root splitting");
    let environment = [
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT", "1"),
        ("FLUX_BACKEND_UNITS", "8"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
    ];
    let socket = std::env::temp_dir().join(format!("fx-root-{}.sock", std::process::id()));
    let daemon = Daemon::start_with_compiler(&compiler, root, socket.clone(), false, &environment);
    let write = |edit, value: &str, label: &str| {
        use std::fmt::Write;
        let mut text = String::from("fn main() { let sum = base::value()");
        for i in 0..12 {
            write!(text, " + root_probe_{i:02}()").unwrap();
        }
        writeln!(text, "; println!(\"{label} {{sum}}\"); }}").unwrap();
        for i in 0..12 {
            let body = if edit == Some(i) { value } else { "10" };
            writeln!(
                text,
                "#[inline(never)] fn root_probe_{i:02}() -> u32 {{ {body} }}"
            )
            .unwrap();
        }
        std::fs::write(root.join("src/main.rs"), text).unwrap();
    };
    let build = || {
        support::process::run(
            Command::new(&client)
                .args(["build", "--offline", "-j2", "--timings"])
                .current_dir(root)
                .envs(environment)
                .env("FLUX_DAEMON_SOCKET", &socket),
            root,
            "root split build",
            Duration::from_secs(120),
        )
        .completed()
    };
    let run = |expected: &[u8]| {
        let result = Command::new(executable(root)).output().unwrap();
        support::oracle::success(&result, "run split executable");
        assert_eq!(result.stdout, expected);
    };
    let record = || {
        let path = root.join("target/flux/debug/app.fresh.json");
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap()
    };

    write(None, "10", "value");
    support::oracle::success(&build(), "ordinary link");
    assert!(record()["native"]["Linked"].is_object());
    let probe = std::fs::read_dir(root.join("target/flux/debug/app.backend-units"))
        .unwrap()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension()? == "o").then_some(path)
        })
        .find_map(|path| {
            let bytes = std::fs::read(path).unwrap();
            let object = object::File::parse(bytes.as_slice()).unwrap();
            if object.symbols().any(|symbol| {
                symbol.is_definition()
                    && symbol.is_global()
                    && (symbol.name().ok() == Some("_main")
                        || symbol.kind() != object::SymbolKind::Text)
            }) {
                return None;
            }
            object
                .symbols()
                .filter(|symbol| symbol.is_definition())
                .find_map(|symbol| {
                    let (_, suffix) = symbol.name().ok()?.split_once("root_probe_")?;
                    suffix.get(..2)?.parse::<usize>().ok()
                })
        })
        .expect("a root probe in a unit without the entry point");
    write(Some(probe), "31", "value");
    let split = build();
    support::oracle::success(&split, "link the first edited root unit");
    let library = record()["native"]["NativeSplit"]["path"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&split.stderr)))
        .to_owned();
    run(b"value 163\n");

    write(Some(probe), "32", "value");
    let reused = build();
    support::oracle::success(&reused, "link the next edit against the same library");
    assert_eq!(record()["native"]["NativeSplit"]["path"], library);
    run(b"value 164\n");
    let unchanged = build();
    support::oracle::success(&unchanged, "reuse the split executable");
    assert!(String::from_utf8_lossy(&unchanged.stderr).contains("Fresh app"));
    std::fs::write(&library, b"corrupt split library").unwrap();
    let recovered = build();
    support::oracle::success(&recovered, "recover from a corrupted split library");
    assert!(!String::from_utf8_lossy(&recovered.stderr).contains("Fresh app"));
    run(b"value 164\n");

    write(Some(probe), "32", "other");
    support::oracle::success(&build(), "fall back after editing the entry point");
    assert!(record()["native"]["Linked"].is_object());
    drop(daemon);
    run(b"other 164\n");
}

#[test]
fn daemon_validates_prefetched_build_dependencies_after_a_library_edit() {
    use std::fmt::Write;

    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-build-prefetch"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    let mut manifest =
        String::from("[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\n");
    let mut lock =
        String::from("version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=[\n");
    let mut locked_libraries = String::new();
    for index in 0..8 {
        let name = format!("dependency{index}");
        let directory = root.join(&name);
        std::fs::create_dir_all(directory.join("src")).unwrap();
        writeln!(manifest, "{name}={{path='{name}'}}").unwrap();
        writeln!(lock, "'{name}',").unwrap();
        writeln!(
            locked_libraries,
            "[[package]]\nname='{name}'\nversion='0.1.0'"
        )
        .unwrap();
        std::fs::write(
            directory.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n"),
        )
        .unwrap();
        std::fs::write(directory.join("src/lib.rs"), "pub fn value() -> u32 { 1 }").unwrap();
    }
    std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        format!("{lock}]\n{locked_libraries}"),
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"{}\", dependency0::value()); }",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxbp-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let build = || {
        support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args(["build", "--offline", "-j2", "--timings"])
                .current_dir(root)
                .env("FLUX_DAEMON_SOCKET", &socket),
            root,
            "prefetched dependency build",
            Duration::from_secs(120),
        )
        .completed()
    };
    support::oracle::success(&build(), "build dependencies");
    std::thread::sleep(Duration::from_millis(2100));
    support::oracle::success(&build(), "remember fresh dependencies");
    let fresh = build();
    support::oracle::success(&fresh, "reuse prefetched dependencies");
    assert!(
        String::from_utf8_lossy(&fresh.stderr).contains("used prefetched library freshness proof"),
        "{}",
        String::from_utf8_lossy(&fresh.stderr)
    );

    let input = root.join("dependency0/src/lib.rs");
    std::fs::write(&input, "pub fn value() -> u32 { false }").unwrap();
    let rejected = build();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("mismatched types"));
    assert_eq!(
        Command::new(executable(root)).output().unwrap().stdout,
        b"1\n"
    );

    std::fs::write(&input, "pub fn value() -> u32 { 2 }").unwrap();
    support::oracle::success(&build(), "rebuild the edited dependency");
    let run = Command::new(executable(root)).output().unwrap();
    support::oracle::success(&run, "run the updated executable");
    assert_eq!(run.stdout, b"2\n");
}

#[test]
fn daemon_check_refreshes_the_workspace_profile() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-profile"));
    let root = scratch.path();
    std::fs::create_dir_all(root.join("app/src")).unwrap();
    let manifest = root.join("Cargo.toml");
    let profile = |debug| {
        std::fs::write(
            &manifest,
            format!("[workspace]\nmembers=['app']\nresolver='3'\n[profile.dev]\ndebug-assertions={debug}\n"),
        )
        .unwrap();
    };
    profile(true);
    std::fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/src/lib.rs"),
        "#[cfg(not(debug_assertions))] pub fn value() -> u32 { false }",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxpf-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let check = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args([
                "check",
                "--offline",
                "--timings",
                "--manifest-path",
                "app/Cargo.toml",
            ])
            .current_dir(root)
            .env("FLUX_DAEMON_SOCKET", &socket);
        let output = support::process::run(&mut command, root, "check", Duration::from_secs(120))
            .completed();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
        (output.status.success(), stderr)
    };
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));
    let (ok, stderr) = check();
    assert!(
        ok && stderr.contains("reused native package plan"),
        "{stderr}"
    );
    profile(false);
    let (ok, stderr) = check();
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    profile(true);
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
}

#[test]
fn daemon_promotes_only_current_checked_executables() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-promote-bin"));
    let root = scratch.path();
    let socket = std::env::temp_dir().join(format!("fxbin-{}.sock", std::process::id()));
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n",
    )
    .unwrap();
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let source = root.join("src/main.rs");
    let library = root.join("base/src/lib.rs");
    let write = |params: &str, body: &str, args: &str| {
        std::fs::write(
            &library,
            format!(
                "struct Token(u64);\n\
             pub fn value({params}) -> u64 {{\n\
                let unwrap: fn(Option<Token>) -> Token = Option::unwrap;\n\
                unwrap(Some(Token({body}))).0\n\
             }}\n"
            ),
        )
        .unwrap();
        std::fs::write(&source, format!(
            "fn main() {{ let v = base::value({args}); println!(\"{{}}\", Some(v).map(|x| x + 1).unwrap()); }}\n"
        )).unwrap();
    };
    let check = || {
        let (ok, log) = check_with_environment(root, &socket, false, &environment);
        assert!(ok, "{log}");
    };
    let promoted = "reused checked executable semantics for app";
    let build = || build_with_environment(root, &socket, false, &environment);
    write("", "4", "");
    check();
    let (log, output) = build();
    assert!(log.contains(promoted), "{log}");
    assert_eq!(output, "5\n");

    write("x: u64", "x + 4294967296", "6");
    check();
    let (log, output) = build();
    assert!(log.contains(promoted), "{log}");
    if !cfg!(debug_assertions) {
        assert!(
            log.contains("reused checked dependency graph for app"),
            "{log}"
        );
    }
    assert_eq!(output, "4294967303\n");
    let reject = |diagnostic: &str| {
        let result = Command::new(env!("CARGO_BIN_EXE_flux"))
            .args(["build", "--offline", "-j2", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success() && log.contains(diagnostic),
            "{log}"
        );
        assert!(!log.contains(promoted), "{log}");
        assert_eq!(
            Command::new(executable(root)).output().unwrap().stdout,
            b"4294967303\n"
        );
    };
    // A successful check cannot authorize a changed caller or callee.
    write("x: u64", "x + 5", "7");
    check();
    std::fs::write(&source, "fn main() { let _: bool = base::value(7); }").unwrap();
    reject("mismatched types");
    write("x: u64", "x + 5", "7");
    check();
    std::fs::write(&library, "pub fn value() -> u64 { 2 }").unwrap();
    reject("argument");

    write("x: u64", "x + 8", "6");
    check();
    std::fs::write(root.join("target/flux/debug/check-abort-app"), b"corrupt").unwrap();
    let (log, output) = build();
    assert!(!log.contains(promoted), "{log}");
    assert_eq!(output, "15\n");
}

#[test]
fn daemon_promotes_only_current_checked_libraries() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-promote-check"));
    let root = scratch.path();
    let socket = std::env::temp_dir().join(format!("fxpromote-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
    ];
    let fresh = root.join("fresh");
    let stale = root.join("stale");
    for path in [&fresh, &stale] {
        package(path);
        std::fs::create_dir_all(path.join("leaf/src")).unwrap();
        std::fs::write(
            path.join("leaf/Cargo.toml"),
            "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
        )
        .unwrap();
        std::fs::write(
            path.join("base/Cargo.toml"),
            "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild='build.rs'\n\
             [dependencies]\nleaf={path='../leaf'}\n",
        )
        .unwrap();
        std::fs::write(
            path.join("Cargo.lock"),
            "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n\
             [[package]]\nname='base'\nversion='0.1.0'\ndependencies=['leaf']\n\
             [[package]]\nname='leaf'\nversion='0.1.0'\n",
        )
        .unwrap();
        std::fs::write(
            path.join("leaf/src/lib.rs"),
            "pub fn value() -> u32 { 7 }\n",
        )
        .unwrap();
        base(path, "leaf::value()", 1);
    }
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = |path: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j2", "--timings"])
            .current_dir(path)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        let output = support::process::run(&mut command, path, "build", Duration::from_secs(120))
            .completed();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    for path in [&fresh, &stale] {
        let (ok, stderr) = check_with_environment(path, &socket, false, &environment);
        assert!(ok, "{stderr}");
    }
    let (ok, stderr) = build(&fresh);
    assert!(
        ok && stderr.contains("reused checked library semantics for base"),
        "{stderr}"
    );
    let output = Command::new(executable(&fresh)).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"7 6 2\n");

    // The checked body of base now has an incompatible dependency.
    std::fs::write(
        stale.join("leaf/src/lib.rs"),
        "pub fn value() -> bool { true }\n",
    )
    .unwrap();
    let (ok, stderr) = build(&stale);
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    assert!(
        !stderr.contains("reused checked library semantics for base"),
        "{stderr}"
    );
}

fn dependency_chain(root: &Path) {
    for directory in ["src", "base/src", "leaf/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nbase={path='base'}\n",
    );
    write(
        "base/Cargo.toml",
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n",
    );
    write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n[[package]]\nname='base'\nversion='0.1.0'\ndependencies=['leaf']\n[[package]]\nname='leaf'\nversion='0.1.0'\n",
    );
    write("leaf/src/lib.rs", "pub fn value() -> u32 { 2 }\n");
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_promotes_the_executable_after_editing_an_intermediate_library() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-promote-chain"));
    let root = scratch.path();
    dependency_chain(root);
    let socket = std::env::temp_dir().join(format!("fxchain-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let edit = |params: &str, expression: &str, args: &str| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!("pub fn value({params}) -> u32 {{ leaf::value() + {expression} }}\n"),
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            format!("fn main() {{ println!(\"{{}}\", base::value({args})); }}\n"),
        )
        .unwrap();
        let (ok, log) = check_with_environment(root, &socket, false, &environment);
        assert!(ok, "{log}");
        log
    };
    let build = || build_with_environment(root, &socket, false, &environment);
    edit("", "1", "");
    assert_eq!(build().1, "3\n");

    // The edited library reserves the check snapshot for its own dependencies.
    edit("n: u32", "n", "5");
    let (log, output) = build();
    assert!(
        log.contains("reused checked dependency graph for app"),
        "{log}"
    );
    assert_eq!(output, "7\n");

    // Change the caller a second time before linking the new signature.
    edit("n: u32, m: u32", "n + m", "5, 8");
    let log = edit("n: u32, m: u32", "n + m", "5, 9");
    assert!(log.contains("reused check dependencies for app"), "{log}");
    assert_eq!(build().1, "16\n");

    // A transitive edit between check and build must invalidate the graph.
    edit("n: u32", "n", "13");
    std::fs::write(
        root.join("leaf/src/lib.rs"),
        "pub fn value() -> u32 { 7 }\n",
    )
    .unwrap();
    let (log, output) = build();
    assert!(
        !log.contains("reused checked dependency graph for app"),
        "{log}"
    );
    assert_eq!(output, "20\n");
}

#[test]
fn daemon_checks_an_edited_dependency_body_before_publishing() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-delta"));
    let root = scratch.path();
    dependency_chain(root);
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write("base/src/offset.rs", "pub const OFFSET: u32 = 0;\n");
    let main = "fn main() { let n: u32 = base::value(); println!(\"{n}\"); }\n";
    write("src/main.rs", main);
    let body = |change: &str| {
        write(
            "base/src/lib.rs",
            &format!(
                "mod offset;\npub fn value() -> u32 {{ const HERE: u32 = 0; edited(leaf::value() + offset::OFFSET + HERE) }}\nfn edited(v: u32) -> u32 {{ {change:<72} }}\n"
            ),
        );
    };
    let socket = std::env::temp_dir().join(format!("fxdt-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_CHECK_GRAPH", "1"),
        ("FLUX_EXPERIMENT_CHECK_ADDITIONS", "1"),
        ("FLUX_EXPERIMENT_ADDITION_RELINK", "1"),
        ("FLUX_EXPERIMENT_PROJECT_ADDITION", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_PREFETCH_CHECK_GRAPH", "1"),
        ("FLUX_EXPERIMENT_CHECK_EDIT_STAMPS", "1"),
        ("FLUX_EXPERIMENT_CHECK_DEPENDENCY_PROOF", "1"),
        ("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_COLD_CHECK_RETENTION", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let invoke = |verb: &str, cold: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args([verb, "--offline", "-j2", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        if verb == "build" {
            command.arg("--jit");
        }
        if cold {
            command.env("FLUX_DAEMON", "0");
        }
        let output =
            support::process::run(&mut command, root, verb, Duration::from_secs(120)).completed();
        (
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let delta = "Checked base (edited body only)";
    body("v + 0");
    assert!(invoke("check", false).0);
    body("v + 1");
    let (ok, stderr) = invoke("check", false);
    assert!(ok && !stderr.contains(delta), "{stderr}");
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && stderr.contains("fresh check graph validation") && stderr.contains("Fresh base"),
        "{stderr}"
    );
    // The graph proof only retains archives whose stamps have settled.
    std::thread::sleep(Duration::from_millis(2100));
    body("let read = || v; read() * 2");
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && stderr.contains(delta) && stderr.contains("Fresh app"),
        "{stderr}"
    );
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && stderr.contains("reused check graph validation")
            && stderr.contains("used prefetched check graph proof")
            && stderr.contains("reused checked dependency identities"),
        "{stderr}"
    );
    for replacement in ["v\n    + 123 /* café */", "v"] {
        write(
            "base/src/lib.rs",
            &format!(
                "mod offset;\npub fn value() -> u32 {{ const HERE: u32 = 0; edited(leaf::value() + offset::OFFSET + HERE) }}\nfn edited(v: u32) -> u32 {{ {replacement} }}\n"
            ),
        );
        let (ok, stderr) = invoke("check", false);
        assert!(ok && stderr.contains(delta), "{stderr}");
    }
    let (ok, stderr) = invoke("build", false);
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));
    let baseline = std::fs::read_to_string(root.join("base/src/lib.rs")).unwrap();
    let before = std::fs::read(executable(root)).unwrap();
    write(
        "base/src/lib.rs",
        &format!("{baseline}\npub fn unused_export() -> u32 {{ 3 }}\n"),
    );
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    let (ok, stderr) = invoke("build", false);
    assert!(
        ok && stderr.contains("Reused app after adding base::unused_export"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(executable(root)).unwrap(), before);

    let edited = baseline.replace(" { v }", " { v + 5 }");
    assert_ne!(edited, baseline);
    let added = "Checked base (added function new_export)";
    let relinked = "Relinked app after adding base::new_export";
    for (result, valid) in [("[7; 2]", true), ("[7; 3]", false), ("[8; 2]", true)] {
        write(
            "base/src/lib.rs",
            &format!(
                "{edited}\n#[allow(dead_code)] pub fn new_export() -> [u32; 2] {{ {result} }}\n"
            ),
        );
        let (ok, stderr) = invoke("check", false);
        assert_eq!(ok, valid, "{stderr}");
        if valid {
            assert!(
                stderr.contains(added)
                    && stderr.contains("checked added function in isolation")
                    && stderr.contains("Fresh app"),
                "{stderr}"
            );
            let (ok, stderr) = invoke("build", false);
            assert!(ok && stderr.contains(relinked), "{stderr}");
            let result = Command::new(executable(root)).output().unwrap();
            assert!(result.status.success());
            assert_eq!(result.stdout, b"7\n");
        } else {
            assert!(
                stderr.contains("mismatched types")
                    && !stderr.contains("checked added function in isolation"),
                "{stderr}"
            );
        }
    }

    write(
        "base/src/lib.rs",
        &format!("{edited}\npub fn new_export() -> &'static u32 {{ let local = 3; &local }}\n"),
    );
    let (ok, stderr) = invoke("check", false);
    assert!(
        !ok && stderr.contains("cannot return reference to local variable")
            && !stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    write(
        "base/src/lib.rs",
        &format!("{edited}\npub fn new_export<'a, T>(value: &'a T) -> &'a T {{ value }}\n"),
    );
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    write(
        "base/src/lib.rs",
        &format!("{edited}\n#[allow(dead_code)] pub fn new_export() -> [u32; 2] {{ [8; 2] }}\n"),
    );

    write(
        "src/main.rs",
        "fn main() { println!(\"{}\", base::new_export()[0]); }\n",
    );
    let (ok, stderr) = invoke("build", false);
    assert!(ok && !stderr.contains(relinked), "{stderr}");
    let result = Command::new(executable(root)).output().unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"8\n");
    write("src/main.rs", main);

    write("base/src/offset.rs", "pub const OFFSET: u32 = false;\n");
    let (ok, stderr) = invoke("check", false);
    assert!(
        !ok && !stderr.contains(delta) && stderr.contains("mismatched types"),
        "{stderr}"
    );
    write("base/src/offset.rs", "pub const OFFSET: u32 = 0;\n");
    body("let read = || v; read() * 2");
    assert!(invoke("build", false).0);
    let output = Command::new(executable(root)).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"4\n");

    for (bad, diagnostic) in [
        ("false", "mismatched types"),
        (
            "let x = 255u8; (x + 1) as u32",
            "arithmetic operation will overflow",
        ),
        (
            "let mut x = v; let r = &mut x; x = 1; *r",
            "because it is borrowed",
        ),
    ] {
        body(bad);
        for cold in [false, true] {
            let (ok, stderr) = invoke("check", cold);
            assert!(
                !ok && !stderr.contains(delta) && stderr.contains(diagnostic),
                "{stderr}"
            );
        }
    }

    body("v + 4");
    let (ok, stderr) = invoke("check", false);
    assert!(ok && stderr.contains(delta), "{stderr}");
    write(
        "src/main.rs",
        "fn main() { let _: bool = base::value(); }\n",
    );
    let (ok, stderr) = invoke("check", false);
    assert!(
        !ok && !stderr.contains(delta) && stderr.contains("mismatched types"),
        "{stderr}"
    );

    write("src/main.rs", main);
    body("assert!(v < 10); v + 7");
    let (ok, stderr) = invoke("check", false);
    assert!(
        ok && !stderr.contains(delta) && stderr.contains("Checking base"),
        "{stderr}"
    );

    let public = |length| {
        write(
            "base/src/lib.rs",
            &format!(
                "pub fn value() -> u32 {{ edited(leaf::value()) }}\n\
                 fn edited(v: u32) -> u32 {{ v + 7 }}\n\
                 pub fn extra() -> [u32; {length}] {{ [0; {length}] }}\n"
            ),
        );
    };
    let reuse = "reused check dependencies for base";
    for length in [1, 2] {
        public(length);
        let (ok, stderr) = invoke("check", false);
        assert!(ok && stderr.contains("Checking app"), "{stderr}");
        assert!(stderr.contains(reuse), "{stderr}");
    }
    write("leaf/src/lib.rs", "pub fn value() -> u64 { 2 }\n");
    for cold in [false, true] {
        let (ok, stderr) = invoke("check", cold);
        assert!(
            !ok && !stderr.contains(reuse) && stderr.contains("mismatched types"),
            "{stderr}"
        );
    }
}

#[test]
fn daemon_reuses_built_executable_after_checking_an_unreachable_addition() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-bin-addition"));
    let root = scratch.path();
    package(root);
    base(root, "1", 2);
    let source = root.join("src/main.rs");
    let main = std::fs::read_to_string(&source)
        .unwrap()
        .replace("add_one(1)", "add_one(step())");
    let call = "unused_entry_probe()";
    let padding = " ".repeat(call.len() - 1);
    let original = format!("{main}\nfn step() -> u32 {{ 1{padding} }}\n");
    std::fs::write(&source, &original).unwrap();
    let append = |body| {
        std::fs::write(
            &source,
            format!("{original}\npub fn unused_entry_probe() -> u32 {{ {body} }}\n"),
        )
        .unwrap();
    };
    let socket = std::env::temp_dir().join(format!("fxadd-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_CHECK_GRAPH", "1"),
        ("FLUX_EXPERIMENT_CHECK_ADDITIONS", "1"),
        ("FLUX_EXPERIMENT_ADDITION_RELINK", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let invoke = |verb| {
        let output = support::process::run(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args([verb, "--offline", "-j2", "--timings"])
                .current_dir(root)
                .envs(environment)
                .env("FLUX_DAEMON_SOCKET", &socket),
            root,
            verb,
            Duration::from_secs(120),
        )
        .completed();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
        (output.status.success(), stderr)
    };
    let build = || {
        let (ok, stderr) = invoke("build");
        assert!(ok, "{stderr}");
        stderr
    };
    build();
    let before = std::fs::read(executable(root)).unwrap();
    let (ok, stderr) = invoke("check");
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));

    let reused = "Reused app after adding unused_entry_probe";
    append("13");
    let (ok, stderr) = invoke("check");
    assert!(
        ok && stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    let stderr = build();
    assert!(stderr.contains(reused), "{stderr}");
    assert_eq!(std::fs::read(executable(root)).unwrap(), before);
    let stderr = build();
    assert!(stderr.contains("Fresh app"), "{stderr}");
    let (ok, stderr) = invoke("check");
    assert!(ok && stderr.contains("Fresh app"), "{stderr}");

    append("false");
    for verb in ["check", "build"] {
        let (ok, stderr) = invoke(verb);
        assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
        assert_eq!(std::fs::read(executable(root)).unwrap(), before);
    }

    let edited = format!(
        "{}\npub fn unused_entry_probe() -> u32 {{ 13 }}\n",
        original.replace(&format!("1{padding}"), &format!("3{padding}"))
    );
    std::fs::write(&source, &edited).unwrap();
    let (ok, stderr) = invoke("check");
    assert!(
        ok && stderr.contains("Checked app (step body only)"),
        "{stderr}"
    );
    let stderr = build();
    assert!(!stderr.contains(reused), "{stderr}");
    let edited_binary = std::fs::read(executable(root)).unwrap();
    std::thread::sleep(Duration::from_millis(2100));

    std::fs::write(
        &source,
        format!("{edited}\npub fn unused_probe_1() -> usize {{ 7 }}\n"),
    )
    .unwrap();
    let (ok, stderr) = invoke("check");
    assert!(
        ok && stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    let reused_second = "Reused app after adding unused_probe_1";
    let stderr = build();
    assert!(stderr.contains(reused_second), "{stderr}");
    assert_eq!(std::fs::read(executable(root)).unwrap(), edited_binary);

    let with_second = std::fs::read_to_string(&source).unwrap();
    std::fs::write(
        &source,
        format!("{with_second}\npub fn unused_probe_10() -> usize {{ 8 }}\n"),
    )
    .unwrap();
    let (ok, stderr) = invoke("check");
    assert!(
        ok && stderr.contains("checked added function in isolation"),
        "{stderr}"
    );
    let reused_third = "Reused app after adding unused_probe_10";
    let stderr = build();
    assert!(stderr.contains(reused_third), "{stderr}");
    assert!(
        stderr.contains("reused addition library freshness proof"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(executable(root)).unwrap(), edited_binary);

    let three = std::fs::read_to_string(&source).unwrap();
    for declaration in [
        "pub fn unused_probe_1() -> usize { 9 }",
        "pub fn unused_probe_11() -> usize { unused_probe_1(true) }",
    ] {
        std::fs::write(&source, format!("{three}\n{declaration}\n")).unwrap();
        let (ok, stderr) = invoke("check");
        assert!(
            !ok && !stderr.contains("checked added function in isolation"),
            "{stderr}"
        );
    }
    std::fs::write(&source, three).unwrap();

    base(root, "4", 2);
    let stderr = build();
    assert!(!stderr.contains(reused_third), "{stderr}");
    let result = Command::new(executable(root)).output().unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"4 7 4\n");

    let with_call = std::fs::read_to_string(&source)
        .unwrap()
        .replace(&format!("3{padding}"), call);
    std::fs::write(&source, with_call).unwrap();
    let (ok, stderr) = invoke("check");
    assert!(ok && !stderr.contains("step body only"), "{stderr}");
    build();
    let result = Command::new(executable(root)).output().unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"4 7 14\n");
}

#[test]
fn daemon_reuses_only_unused_exports() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-unused-exports"));
    let root = scratch.path();
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n",
    )
    .unwrap();
    let library = root.join("base/src/lib.rs");
    let write = |value: &str, width: u32, element: &str| {
        std::fs::write(&library, format!(
            "pub fn value() -> u32 {{ {value} }}\npub fn spare() -> [u32; {width}] {{ [{element}; {width}] }}\n"
        )).unwrap();
    };
    let caller = root.join("src/main.rs");
    std::fs::write(&caller, r#"fn main() { println!("{}", base::value()); }"#).unwrap();
    let socket = std::env::temp_dir().join(format!("fxunused-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENT_UNUSED_EXPORTS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let check = |local| check_with_environment(root, &socket, local, &environment);
    let build = || build_with_environment(root, &socket, false, &environment);
    let hit = "Reused app after checking unused base::spare";
    let verify = |reuse, expected: &str| {
        let (ok, log) = check(false);
        assert!(ok, "{log}");
        assert_eq!(log.contains(hit), reuse, "{log}");
        let (log, output) = build();
        assert_eq!(log.contains(hit), reuse, "{log}");
        assert_eq!(output, expected);
    };
    write("7", 1, "3");
    verify(false, "7\n");
    write("7", 12, "3");
    verify(true, "7\n");
    write("7", 13, "false");
    for local in [false, true] {
        let (ok, log) = check(local);
        assert!(
            !ok && log.contains("mismatched types") && !log.contains(hit),
            "{log}"
        );
    }
    write("7", 14, "3");
    verify(true, "7\n");
    std::fs::write(executable(root), b"invalid executable").unwrap();
    write("7", 15, "3");
    let (log, output) = build();
    assert!(!log.contains(hit), "{log}");
    assert_eq!(output, "7\n");

    // The public caller inside the library observes this edit.
    write("spare()[0]", 14, "3");
    verify(false, "3\n");
    write("spare()[0]", 15, "4");
    verify(false, "4\n");
    write("7", 16, "5");
    verify(false, "7\n");
    write("7", 17, "6");
    verify(true, "7\n");

    // Starting to import the function must materialize the pending change.
    std::fs::write(
        &caller,
        r#"use base::spare as read;
fn main() { let a: [u32; 17] = read(); println!("{}", a[0]); }"#,
    )
    .unwrap();
    verify(false, "6\n");
    write("7", 18, "6");
    for local in [false, true] {
        let (ok, log) = check(local);
        assert!(
            !ok && log.contains("mismatched types") && !log.contains(hit),
            "{log}"
        );
    }
}

fn independent_libraries(root: &Path) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("base/src")).unwrap();
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n",
    )
    .unwrap();
    // Independent libraries put specialization and native root reuse in
    // the executable instead of a single library covering the entire graph.
    std::fs::create_dir_all(root.join("extra/src")).unwrap();
    std::fs::write(
        root.join("extra/Cargo.toml"),
        "[package]\nname='extra'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("extra/src/lib.rs"),
        "pub fn sum() -> u32 { vec![1u32, 2].iter().sum() }",
    )
    .unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nbase={path='base'}\nextra={path='extra'}\n").unwrap();
    std::fs::write(root.join("Cargo.lock"), "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base','extra']\n[[package]]\nname='base'\nversion='0.1.0'\n[[package]]\nname='extra'\nversion='0.1.0'\n").unwrap();
}

/// No file is two seconds old here, so nothing from an earlier request may
/// stand for one.
#[test]
fn daemon_sees_damaged_outputs_right_after_a_build() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-damage"));
    let root = scratch.path();
    independent_libraries(root);
    std::fs::write(root.join("base/src/lib.rs"), "pub fn value() -> u32 { 7 }").unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        r#"fn main() { println!("{}", base::value() + extra::sum()); }"#,
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxdamage-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    for _ in 0..2 {
        assert_eq!(build(root, &socket, false).1, "10\n");
    }
    let mut outputs: Vec<_> = std::fs::read_dir(root.join("target/flux/debug/deps"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|name| name == "flib"))
        .collect();
    assert_eq!(outputs.len(), 2);
    outputs.push(executable(root));
    for path in outputs {
        let bytes = std::fs::read(&path).unwrap();
        for position in [bytes.len() / 3, bytes.len() - 1] {
            let mut damaged = bytes.clone();
            damaged[position] ^= 0x55;
            std::fs::write(&path, &damaged).unwrap();
            assert_eq!(build(root, &socket, false).1, "10\n");
            assert_ne!(std::fs::read(&path).unwrap(), damaged, "{}", path.display());
        }
    }
}

/// The daemon keeps its proof that a build's archives are fresh for later
/// checks. An edit and a damaged archive have to end it.
#[test]
fn daemon_checks_drop_a_kept_proof_of_built_libraries() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-built-proof"));
    let root = scratch.path();
    independent_libraries(root);
    let base = root.join("base/src/lib.rs");
    std::fs::write(&base, "pub fn value() -> u32 { 7 }").unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        r#"fn main() { let a: u32 = base::value(); println!("{}", a + extra::sum()); }"#,
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxproof-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let check = || check_with_environment(root, &socket, false, &[]);
    let built = || {
        let directory = std::fs::read_dir(root.join("target/flux/debug/deps")).unwrap();
        directory
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|name| name == "flib"))
            .collect::<Vec<_>>()
    };
    assert_eq!(build(root, &socket, false).1, "10\n");
    let archives = built();
    // Only settled archives can be proved fresh for a later request.
    std::thread::sleep(Duration::from_millis(2100));
    let (ok, log) = check();
    assert!(ok && log.contains("Checking app"), "{log}");
    assert!(
        !log.contains("Checking base") && !log.contains("Checking extra"),
        "{log}"
    );
    assert_eq!(
        built().len(),
        archives.len(),
        "a checked library was written"
    );
    let (ok, log) = check();
    assert!(ok && !log.contains("Checking"), "{log}");
    assert!(log.contains("reused library freshness proof"), "{log}");

    std::fs::write(&base, "pub fn value() -> bool { false }").unwrap();
    let (ok, log) = check();
    assert!(!ok && log.contains("mismatched types"), "{log}");
    std::fs::write(&base, "pub fn value() -> u32 { 8 }").unwrap();
    let (ok, log) = check();
    assert!(ok && log.contains("Checking base"), "{log}");
    assert!(!log.contains("Checking extra"), "{log}");
    let (ok, log) = check();
    assert!(ok && !log.contains("Checking"), "{log}");

    let extra = archives
        .iter()
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("extra-")
        })
        .unwrap();
    let mut bytes = std::fs::read(extra).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x55;
    std::fs::write(extra, bytes).unwrap();
    let (ok, log) = check();
    assert!(ok && log.contains("Checking extra"), "{log}");
}

#[test]
fn daemon_reuses_only_unchanged_dependency_archives() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-check-leaf"));
    let root = scratch.path();
    independent_libraries(root);
    let base = root.join("base/src/lib.rs");
    std::fs::write(&base, "pub fn value() -> u32 { 7 }").unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        r#"fn main() { let a: u32 = base::value(); println!("{}", a + extra::values()[0]); }"#,
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxleaf-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENT_CHECK_PREFIX_CACHE", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let hit = "reused 1 unchanged dependency archives";
    let check = |local| check_with_environment(root, &socket, local, &environment);
    for width in 1..=3 {
        std::fs::write(
            root.join("extra/src/lib.rs"),
            format!("pub fn values() -> [u32; {width}] {{ [{width}; {width}] }}"),
        )
        .unwrap();
        let (ok, log) = check(false);
        assert!(ok, "{log}");
        if width == 3 && !cfg!(debug_assertions) {
            assert!(log.contains(hit), "{log}");
        }
        let (_, output) = build_with_environment(root, &socket, false, &environment);
        assert_eq!(output, format!("{}\n", 7 + width));
    }
    // A change earlier in the import order invalidates the saved tables.
    std::fs::write(&base, "pub fn value() -> bool { false }").unwrap();
    for local in [false, true] {
        let (ok, log) = check(local);
        assert!(
            !ok && !log.contains(hit) && log.contains("mismatched types"),
            "{log}"
        );
    }
}

#[test]
fn daemon_checks_public_bodies_and_reuses_single_probes() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-public-body"));
    let root = scratch.path();
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxpub-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "1"),
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_PUBLIC_BODY_CHECK", "1"),
        ("FLUX_EXPERIMENT_SYNC_CHECK_CACHE", "1"),
        ("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_PROMOTE_EDITED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_EXECUTABLE", "1"),
        ("FLUX_EXPERIMENT_CHECKED_BUILD", "1"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_SINGLE_PROBE", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let caller = root.join("src/main.rs");
    std::fs::write(
        &caller,
        r#"fn main() { let v: u32 = base::value(7); println!("{} {}", v, base::sum()); }"#,
    )
    .unwrap();
    let write = |attr: &str, ty: &str, body: &str| {
        std::fs::write(root.join("base/src/lib.rs"), format!(
            "{attr}pub fn value(n: u32) -> {ty} {{ {body} }}\npub fn sum() -> u32 {{ vec![1u32, 2].iter().sum() }}\n"
        )).unwrap();
    };
    let check = |local| check_with_environment(root, &socket, local, &environment);
    let build = || build_with_environment(root, &socket, false, &environment);
    let delta = "Checked base (value body only)";
    let probe = "reused specialization probe objects";
    let verify = |body: &str, want_delta, expected: &str| {
        write("", "u32", body);
        let (ok, log) = check(false);
        assert!(ok, "{log}");
        assert_eq!(log.contains(delta), want_delta, "{log}");
        let (log, actual) = build();
        assert_eq!(actual, expected, "{log}");
        log
    };
    verify("n + 1", false, "8 3\n");
    let log = verify("n + 2", false, "9 3\n");
    assert!(
        log.contains("reused checked library semantics for base"),
        "{log}"
    );
    let log = verify("n + 3", true, "10 3\n");
    assert!(
        !log.contains("reused checked library semantics for base"),
        "{log}"
    );
    if !cfg!(debug_assertions) {
        assert!(log.contains(probe), "{log}");
        let cached = root.join("target/flux/debug/app.specialization-probe.backend-units/probe.o");
        assert!(cached.is_file());
        std::fs::write(cached, b"bad object").unwrap();
    }
    let log = verify("n + 4", true, "11 3\n");
    assert!(!log.contains(probe), "{log}");
    // A fresh process must see the current body even after the daemon
    // succeeded without publishing the new check archive.
    let (log, output) = build_with_environment(root, &socket, true, &environment);
    assert_eq!(output, "11 3\n", "{log}");
    write("", "u32", "let x = n; x = n + 1; x");
    for local in [false, true] {
        let (ok, log) = check(local);
        assert!(
            !ok && !log.contains(delta) && log.contains("cannot assign twice"),
            "{log}"
        );
    }
    for (ty, body) in [("u32", "false"), ("bool", "n == 7")] {
        write("", ty, body);
        for local in [false, true] {
            let (ok, log) = check(local);
            assert!(
                !ok && !log.contains(delta) && log.contains("mismatched types"),
                "{log}"
            );
        }
    }
    for body in ["n + 5", "n + 6"] {
        write("#[inline] ", "u32", body);
        let (ok, log) = check(false);
        assert!(ok && !log.contains(delta), "{log}");
    }
    // Another process can validate the published records and observe the edit.
    let (ok, log) = check(true);
    assert!(ok && log.contains("Fresh base"), "{log}");
    let (log, output) = build_with_environment(root, &socket, true, &environment);
    assert_eq!(output, "13 3\n", "{log}");
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_relinks_only_when_specialization_skipped_dependency_bodies() {
    use std::fmt::Write;

    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-unread-mir"));
    let root = scratch.path();
    package(root);
    // The first library is eager. Its full archive must still match.
    std::fs::create_dir_all(root.join("inner/src")).unwrap();
    std::fs::write(
        root.join("inner/Cargo.toml"),
        "[package]\nname='inner'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    let inner = root.join("inner/src/lib.rs");
    std::fs::write(&inner, "pub fn offset() -> u32 { 1 }").unwrap();
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n[dependencies]\ninner={path='../inner'}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n\
         [[package]]\nname='base'\nversion='0.1.0'\ndependencies=['inner']\n\
         [[package]]\nname='inner'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        r#"fn main() { println!("{} {}", base::value(), base::sum()); }"#,
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxunread-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_SINGLE_PROBE", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_UNREAD_SPECIALIZATIONS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    // Make the library large enough to index its MIR in lazy groups.
    let mut functions = String::new();
    for i in 0..64 {
        writeln!(functions, "pub fn f{i}() -> u32 {{ {i} }}").unwrap();
    }
    let run = |value, sum: &str, expected, local| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!(
                "{functions}pub fn value() -> u32 {{ {value} }}\npub fn sum() -> u32 {{ {sum} }}\n"
            ),
        )
        .unwrap();
        let (log, output) = build_with_environment(root, &socket, local, &environment);
        assert_eq!(output, format!("{value} {expected}\n"), "{log}");
        log
    };
    let unchanged = "vec![inner::offset(), 2].iter().sum()";
    let hit = "relinked with cached dependency specializations";
    let lowered = "demand specialization dependency IR";
    let unread = "specialization skipped the last library's function bodies";
    let first = run(3, unchanged, 3, false);
    assert!(first.contains(unread), "{first}");
    for (value, local) in [(4, false), (5, true)] {
        let log = run(value, unchanged, 3, local);
        assert!(log.contains(hit) && !log.contains(lowered), "{log}");
    }
    let object = root.join("target/flux/debug/app.demand.dependency-specializations");
    std::fs::write(object, b"bad specialization").unwrap();
    let log = run(6, unchanged, 3, false);
    assert!(!log.contains(hit) && log.contains(lowered), "{log}");
    std::fs::write(&inner, "pub fn offset() -> u32 { 2 }").unwrap();
    let log = run(6, unchanged, 4, false);
    assert!(!log.contains(hit) && log.contains(lowered), "{log}");
    // The public signatures still match, but the new instance is different.
    let wider = "vec![3u64, 4].iter().sum::<u64>() as u32";
    let log = run(7, wider, 7, false);
    assert!(!log.contains(hit) && log.contains(lowered), "{log}");
    // This iterator instantiates a closure that calls back into the library.
    let callback = "vec![1u32, 2].iter().map(|n| *n + value()).sum()";
    for value in [8, 9] {
        let log = run(value, callback, 3 + 2 * value, false);
        assert!(
            !log.contains(unread) && !log.contains(hit) && log.contains(lowered),
            "{log}"
        );
    }
}

#[test]
fn daemon_rebuilds_only_the_isolated_entry() {
    use std::fmt::Write;

    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-entry-probe"));
    let root = scratch.path();
    independent_libraries(root);
    std::fs::write(
        root.join("base/src/lib.rs"),
        "pub fn sum() -> u32 { vec![1u32, 2].iter().sum() }",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxentry-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_NATIVE_ORDINALS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1"),
        ("FLUX_EXPERIMENT_ENTRY_LINK", "1"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "4"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_EXECUTABLE", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT", "1"),
        ("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT", "1"),
        ("FLUX_EXPERIMENT_ENTRY_PROBE", "1"),
        ("FLUX_EXPERIMENT_CHECK_PREFIX_CACHE", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    // Cross the executable partition threshold with shallow call trees.
    let mut helpers = String::from("fn total() -> usize { 0");
    for i in 0..32 {
        write!(helpers, " + group{i}()").unwrap();
    }
    writeln!(helpers, " }}").unwrap();
    for i in 0..32 {
        write!(helpers, "fn group{i}() -> usize {{ 0").unwrap();
        for j in 0..32 {
            write!(helpers, " + leaf{i}_{j}()").unwrap();
        }
        writeln!(helpers, " }}").unwrap();
        for j in 0..32 {
            writeln!(helpers, "fn leaf{i}_{j}() -> usize {{ 1 }}").unwrap();
        }
    }
    let library = |width, param: &str| {
        std::fs::write(
            root.join("extra/src/lib.rs"),
            format!("pub fn value({param}) -> [u32; {width}] {{ [1; {width}] }}\n"),
        )
        .unwrap();
    };
    let caller = |arg: &str, extra: &str, body: &str| {
        std::fs::write(
            root.join("src/main.rs"),
            format!(
                r#"{helpers}
fn other() -> usize {{ {extra} }}
fn main() {{
    let v = extra::value({arg}).len();
    let f = || {body};
    println!("{{}}", v + other() + f() + base::sum() as usize);
}}"#
            ),
        )
        .unwrap();
    };
    let verify = |value, hit: bool| {
        let (ok, log) = check_with_environment(root, &socket, false, &environment);
        assert!(ok, "{log}");
        let (log, output) = build_with_environment(root, &socket, false, &environment);
        assert_eq!(output, format!("{value}\n"), "{log}");
        assert_eq!(
            log.contains("non-entry probe units"),
            hit && !cfg!(debug_assertions),
            "output {value}\n{log}"
        );
        if !hit {
            assert!(!log.contains("linked native entry and dependency"), "{log}");
            assert!(
                !log.contains("reused native library for entry and dependency"),
                "{log}"
            );
        }
        log
    };
    library(3, "");
    caller("", "0", "total()");
    verify(1030, false);
    library(4, "");
    verify(1031, true);
    library(5, "_n: u32");
    caller("5", "0", "total()");
    let log = verify(1032, true);
    if !cfg!(debug_assertions) {
        assert!(
            log.contains("reused native library for entry and dependency"),
            "{log}"
        );
    }

    // Debug compilers eagerly decode dependencies and skip the demand probe.
    // Corrupt an existing unit in whichever cache this compiler uses.
    let units = if cfg!(debug_assertions) {
        "app.backend-units"
    } else {
        "app.specialization-probe.backend-units"
    };
    let object = root.join("target/flux/debug").join(units).join("unit-0.o");
    assert!(object.is_file());
    std::fs::write(object, b"stale").unwrap();
    library(6, "_n: u32");
    verify(1033, false);
    caller("5", "1", "total()");
    verify(1034, false);
    caller("5", "1", "total() + 1");
    verify(1035, false);
    // A reference outside main makes even a return-type-only edit observable.
    caller("5", "extra::value(1).len()", "total()");
    verify(1039, false);
    library(7, "_n: u32");
    verify(1041, false);
    caller("5", "0", "total() + extra::value(1).len()");
    verify(1041, false);
    library(8, "_n: u32");
    verify(1043, false);
    caller("5", "0", "total()");
    library(9, "_n: u32");
    verify(1036, false);
    library(10, "_n: u32");
    verify(1037, true);
    // An edit to an earlier archive invalidates the retained library even
    // when its public symbols stay the same.
    let base = root.join("base/src/lib.rs");
    let original = std::fs::read_to_string(&base).unwrap();
    std::fs::write(&base, original.replace("1u32, 2", "1u32, 3")).unwrap();
    library(11, "_n: u32");
    verify(1039, false);
    std::fs::write(&base, original).unwrap();
    library(10, "_n: u32");
    caller(
        "5",
        "{ let p: fn(u32) -> [u32; 10] = extra::value; p(1).len() }",
        "total()",
    );
    verify(1047, false);
    caller("5", "0", "total()");
    library(8, "_n: bool");
    for local in [false, true] {
        let (ok, log) = check_with_environment(root, &socket, local, &environment);
        assert!(!ok && log.contains("mismatched types"), "{log}");
    }
}

#[test]
fn daemon_prepares_the_native_library_on_the_first_checked_edit() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-early-root"));
    let root = scratch.path();
    independent_libraries(root);
    let library = root.join("base/src/lib.rs");
    // Both libraries request concrete built-ins. Resolving the iterator's
    // associated types needs the dependency impl index even without source.
    std::fs::write(
        &library,
        "pub fn value() -> u32 { let n: u32 = 3u16.into(); vec![n, 4].iter().map(|n| *n).sum() }",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxearly-{}.sock", std::process::id()));
    let environment = [
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "4"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_EXECUTABLE", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT", "1"),
        ("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT", "1"),
        ("FLUX_EXPERIMENT_EARLY_ROOT_SPLIT", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_ROOTS", "1"),
        ("FLUX_EXPERIMENT_DIRECT_BUILTIN_ROOTS", "1"),
        ("FLUX_EXPERIMENT_REUSE_SPECIALIZATION_GRAPH", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let edit = |body: &str| {
        std::fs::write(root.join("src/main.rs"), format!(
            "fn main() {{ println!(\"{{}}\", base::value() + extra::sum() + seed()); }}\nfn seed() -> u32 {{ {body} }}\n#[allow(dead_code)]\nfn identity<T>(x: T) -> T {{ x }}\n"
        )).unwrap();
        check_with_environment(root, &socket, false, &environment)
    };
    let build = || build_with_environment(root, &socket, false, &environment);
    let (ok, log) = edit("10");
    assert!(ok, "{log}");
    let (initial, output) = build();
    assert_eq!(output, "20\n");
    let (ok, log) = edit("11");
    assert!(ok && log.contains("Checked app (seed body only)"), "{log}");
    let (first, output) = build();
    assert_eq!(output, "21\n");
    let (ok, log) = edit("12");
    assert!(ok, "{log}");
    let (second, output) = build();
    assert_eq!(output, "22\n");
    if !cfg!(debug_assertions) {
        assert!(
            initial.contains("reused checked dependency graph for app"),
            "{initial}"
        );
        assert!(
            initial.contains("library object requirements:"),
            "{initial}"
        );
        assert!(
            initial.contains("reused native dependency graph for specialization"),
            "{initial}"
        );
        assert!(
            first.contains("reused native build dependencies for app"),
            "{first}"
        );
        assert!(
            first.contains("prepared native library during root partitioning"),
            "{first}"
        );
        assert!(second.contains("linked native root unit"), "{second}");
        assert!(
            !second.contains("prepared native debug library"),
            "{second}"
        );
        for (body, expected) in [
            ("identity(13u32)", "23\n"),
            ("identity(16u16) as u32", "26\n"),
            ("identity(17u16).into()", "27\n"),
        ] {
            let (ok, log) = edit(body);
            assert!(ok, "{log}");
            let (log, output) = build();
            assert_eq!(output, expected);
            assert!(
                log.contains("reused native library across a private call change"),
                "{log}"
            );
            assert!(!log.contains("prepared native debug library"), "{log}");
            if body.ends_with(".into()") {
                assert!(!log.contains("with 0 specialization units"), "{log}");
            }
        }
        let (ok, log) = edit("base::value()");
        assert!(ok, "{log}");
        let (log, output) = build();
        assert_eq!(output, "17\n");
        assert!(log.contains("reused verified native link inputs"), "{log}");
        assert!(
            !log.contains("reused native library across a private call change"),
            "{log}"
        );
        // Restore the older interface and then switch back. Both links
        // must use the current edited object and one of the same two libraries.
        for (body, expected) in [
            ("identity(19u16).into()", "29\n"),
            ("base::value()", "17\n"),
        ] {
            let (ok, log) = edit(body);
            assert!(ok, "{log}");
            let (log, output) = build();
            assert_eq!(output, expected);
            assert!(log.contains("linked native root unit"), "{log}");
            assert!(!log.contains("prepared native debug library"), "{log}");
        }
        // A new cache file can have the correct graph key and length but
        // different object bytes. Never trust an unsettled timestamp.
        let cache = root.join("target/flux/debug/app.demand.dependency-specializations");
        let mut bytes = std::fs::read(&cache).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(cache, bytes).unwrap();
        let (ok, log) = edit("14");
        assert!(ok, "{log}");
        let (rebuilt, output) = build();
        assert!(
            rebuilt.contains("demand specialization dependency IR"),
            "{rebuilt}"
        );
        assert_eq!(output, "24\n");
    }
    let (ok, log) = edit("false");
    assert!(!ok && log.contains("mismatched types"), "{log}");
    // A dependency change must invalidate the retained native graph.
    std::fs::write(&library, "pub fn value() -> u32 { 8 }").unwrap();
    let (ok, log) = edit("15");
    assert!(ok, "{log}");
    let (changed, output) = build();
    assert_eq!(output, "26\n");
    // The base library no longer requests an instance. Specialization
    // loads the smaller graph with its own numbering.
    assert!(
        !changed.contains("reused native dependency graph for specialization"),
        "{changed}"
    );
    assert!(
        !changed.contains("reused native build dependencies for app"),
        "{changed}"
    );

    // The argument list is not part of this symbol's mangled name.
    // Changing it and the caller together must not keep the old callee.
    std::fs::write(&library, "pub fn value(n: u32) -> u32 { 8 + n }").unwrap();
    let source = root.join("src/main.rs");
    let caller = std::fs::read_to_string(&source)
        .unwrap()
        .replace("base::value()", "base::value(4)");
    std::fs::write(&source, caller).unwrap();
    let (ok, log) = check_with_environment(root, &socket, false, &environment);
    assert!(ok, "{log}");
    let (log, output) = build();
    assert_eq!(output, "30\n");
    assert!(
        !log.contains("reused native library across a private call change"),
        "{log}"
    );
}

#[test]
fn daemon_reuses_only_in_range_runtime_arguments() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-arguments"));
    let root = scratch.path();
    independent_libraries(root);
    let library = root.join("base/src/lib.rs");
    std::fs::write(
        &library,
        "pub fn value(a: u8, b: u8) -> u32 { (a as u32) * 1000 + b as u32 }",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxarg-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_METADATA_TIMINGS", "1"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_EXECUTABLE", "1"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let write = |arg: &str, other: &str| {
        std::fs::write(root.join("src/main.rs"), format!(
            "fn main() {{ use base::value; assert_eq!(extra::sum(), 3); let v = value(100, {arg}); println!(\"{{}} {{}}\", v, value(100, {other})); }}\n"
        )).unwrap();
    };
    let check = |local| check_with_environment(root, &socket, local, &environment);
    let build = || build_with_environment(root, &socket, false, &environment);
    let delta = "Checked app (main body only)";
    write("100", "100");
    let (ok, log) = check(false);
    assert!(ok, "{log}");
    assert_eq!(build().1, "100100 100100\n");
    for arg in ["105", "204", "255"] {
        write(arg, "100");
        let (ok, log) = check(false);
        assert!(ok && log.contains(delta), "{log}");
        let (log, output) = build();
        assert_eq!(output, format!("100{arg} 100100\n"));
        if !cfg!(debug_assertions) && arg == "255" {
            assert!(log.contains("reused checked crate for app"), "{log}");
            assert!(!log.contains("checked artifact probe"), "{log}");
        }
    }
    // The second call is inside a token tree. Changing it must expand the macro.
    write("100", "101");
    let (ok, log) = check(false);
    assert!(ok && !log.contains(delta), "{log}");
    let (log, output) = build();
    assert!(log.contains("checked artifact probe"), "{log}");
    assert!(
        log.contains("reused checked executable semantics for app"),
        "{log}"
    );
    assert_eq!(output, "100100 100101\n");
    let reject = |expected: &str| {
        for local in [false, true] {
            let (ok, log) = check(local);
            assert!(
                !ok && !log.contains(delta) && log.contains(expected),
                "{log}"
            );
        }
    };
    write("256", "101");
    reject("literal out of range");
    write("100", "999");
    reject("literal out of range");
    write("1/0", "101");
    reject("this operation will panic at runtime");
    // Keep the two operands distinct to catch updating the wrong MIR slot.
    for (before, edit, expected, overflow) in [
        ("120 + 100", "155 + 100", 255, "156 + 100"),
        ("210 - 111", "210 - 201", 9, "210 - 211"),
        ("11 * 11", "11 * 23", 253, "11 * 24"),
    ] {
        write(before, "101");
        assert!(check(false).0);
        let (log, _) = build();
        assert!(
            log.contains("reused checked executable semantics for app"),
            "{log}"
        );
        // The first same-width edit can reuse this promoted build.
        write(edit, "101");
        let (ok, log) = check(false);
        assert!(ok && log.contains(delta), "{log}");
        let (log, output) = build();
        assert_eq!(output, format!("{} 100101\n", 100_000 + expected));
        if !cfg!(debug_assertions) {
            assert!(log.contains("reused checked crate for app"), "{log}");
        }
        write(overflow, "101");
        reject("arithmetic operation will overflow");
    }
    // Replacing the operator or editing both operands needs a fresh proof.
    write("11 + 23", "101");
    let (ok, log) = check(false);
    assert!(ok && !log.contains(delta), "{log}");
    assert_eq!(build().1, "100034 100101\n");
    write("22 + 33", "101");
    let (ok, log) = check(false);
    assert!(ok && !log.contains(delta), "{log}");
    assert_eq!(build().1, "100055 100101\n");
    write("100 + 100", "101");
    assert!(check(false).0);
    assert_eq!(build().1, "100200 100101\n");
    write("101 + 100", "101");
    std::fs::write(
        &library,
        "pub fn value(a: u8, b: i8) -> u32 { (a as u32) * 1000 + b as u32 }",
    )
    .unwrap();
    reject("arithmetic operation will overflow");
    write("200", "101");
    reject("literal out of range");
}

#[test]
fn daemon_rechecks_context_dependent_body_edits() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-position-check"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='positions'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='positions'\nversion='0.1.0'\n",
    )
    .unwrap();
    let source = |edit: &str, separator: &str, after: &str| {
        std::fs::write(
            root.join("src/lib.rs"),
            format!(
                "pub fn value() -> u32 {{ edited() }}\nfn edited() -> u32 {{ {edit} }}{separator}{after}\n"
            ),
        )
        .unwrap();
    };
    let socket = std::env::temp_dir().join(format!("fxpos-{}.sock", std::process::id()));
    let environment = [("FLUX_EXPERIMENT_BODY_DELTA", "1")];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let check = |local| check_with_environment(root, &socket, local, &environment);
    let delta = "Checked positions (edited body only)";
    let column = "pub fn position() -> u32 { column!() }";
    source("1", "\n", column);
    assert!(check(false).0);
    std::thread::sleep(Duration::from_millis(2100));
    source("12345", "\n", column);
    let (ok, stderr) = check(false);
    assert!(ok && stderr.contains(delta), "{stderr}");

    source("1", " ", column);
    assert!(check(false).0);
    std::thread::sleep(Duration::from_millis(2100));
    source("12345", " ", column);
    let (ok, stderr) = check(false);
    assert!(
        ok && stderr.contains("Checking positions") && !stderr.contains(delta),
        "{stderr}"
    );

    let caller = "const fn position() -> u32 { core::panic::Location::caller().line() }\n\
                  const _: [(); 3] = [(); position() as usize];";
    source("1", "\n", caller);
    let (ok, stderr) = check(false);
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));
    source("\n1\n", "\n", caller);
    for local in [false, true] {
        let (ok, stderr) = check(local);
        assert!(
            !ok && !stderr.contains(delta) && stderr.contains("mismatched types"),
            "{stderr}"
        );
    }

    let shared = root.join("src/shared.rs");
    std::fs::write(
        root.join("src/lib.rs"),
        format!(
            r#"
mod first {{
    #[allow(dead_code)] fn source() -> u32 {{ 1 }}
    #[path={shared:?}] pub mod shared;
}}
mod second {{
    #[allow(dead_code)] fn source() -> bool {{ false }}
    #[path={shared:?}] pub mod shared;
}}
pub fn values() -> (u32, u32) {{ (first::shared::read(), second::shared::read()) }}
"#
        ),
    )
    .unwrap();
    let write_shared = |body| {
        std::fs::write(
            &shared,
            format!("pub fn read() -> u32 {{ edited() }}\nfn edited() -> u32 {{ {body} }}\n"),
        )
        .unwrap();
    };
    write_shared("42");
    let (ok, stderr) = check(false);
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));
    write_shared("super::source()");
    for local in [false, true] {
        let (ok, stderr) = check(local);
        assert!(
            !ok && !stderr.contains(delta) && stderr.contains("mismatched types"),
            "{stderr}"
        );
    }
}

/// Builds `app` with `--timings`, through the daemon unless `local`, and
/// returns the build's stderr and the program's output.
fn build(root: &Path, socket: &Path, local: bool) -> (String, String) {
    build_with_environment(root, socket, local, &[])
}

fn build_with_environment(
    root: &Path,
    socket: &Path,
    local: bool,
    environment: &[(&str, &str)],
) -> (String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["build", "--offline", "-j2", "--timings", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
        .current_dir(root)
        .envs(environment.iter().copied())
        .env("FLUX_DAEMON_SOCKET", socket);
    if local {
        command.env("FLUX_DAEMON", "0");
    }
    let output =
        support::process::run(&mut command, root, "build", Duration::from_secs(300)).completed();
    support::oracle::success(&output, "daemon build");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    support::oracle::success(&run, "app");
    (stderr, String::from_utf8(run.stdout).unwrap())
}

#[test]
fn relink_checks_changed_dependency_symbols() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-symbols"));
    let root = scratch.path();
    package(root);
    let edit = |expression: &str| {
        base(root, expression, 10);
        let path = root.join("base/src/lib.rs");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(
            "\nunsafe extern \"C\" { fn abs(n: i32) -> i32; fn tolower(n: i32) -> i32; }\n",
        );
        std::fs::write(path, text).unwrap();
    };
    let socket = std::env::temp_dir().join(format!("fxsym-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_BACKEND_UNITS", "2"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_RELINK_SYMBOLS", "1"),
        ("FLUX_EXPERIMENT_RELINK_UNIT_SYMBOLS", "1"),
        ("FLUX_EXPERIMENT_RELINK_OBJECT_RANGES", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = || build_with_environment(root, &socket, false, &environment);

    edit("unsafe { abs(-41) as u32 }");
    assert_eq!(build().1, "41 15 2\n");
    for value in [42, 43] {
        edit(&format!("unsafe {{ abs(-{value}) as u32 }}"));
        let (stderr, output) = build();
        assert!(stderr.contains("Relinked app"), "{stderr}");
        if value == 43 {
            assert!(stderr.contains("relink unit symbol checks"), "{stderr}");
        }
        assert_eq!(output, format!("{value} 15 2\n"));
    }
    edit("unsafe { tolower(65) as u32 }");
    let (stderr, output) = build();
    assert!(stderr.contains("Compiling app"), "{stderr}");
    assert_eq!(output, "97 15 2\n");
}

#[test]
fn relink_after_a_private_edit_that_moves_a_closure() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-move"));
    let root = scratch.path();
    package(root);
    let write_base = |edit: &str, closure: &str| {
        let source = format!(
            "pub fn generic<T: Into<u32>>(x: T) -> u32 {{ x.into() + 10 }}\n\
             pub fn add_one(x: u32) -> u32 {{ x + 1 }}\n\
             fn invoke(f: impl FnOnce() -> u32) -> u32 {{ f() }}\n\
             #[track_caller]\n\
             fn location() -> u32 {{ std::panic::Location::caller().line() }}\n\
             fn edited() -> u32 {{ {edit} }}\n\
             pub fn value() -> u32 {{ edited() + invoke(|| {closure}) }}\n"
        );
        std::fs::write(root.join("base/src/lib.rs"), &source).unwrap();
        source.lines().count()
    };
    let socket = std::env::temp_dir().join(format!("fxmv-{}.sock", std::process::id()));
    let environment = [("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff")];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = || build_with_environment(root, &socket, false, &environment);

    write_base("40", "1");
    assert_eq!(build().1, "41 15 2\n");
    write_base("40\n+ 1", "1");
    let (stderr, output) = build();
    assert!(stderr.contains("Relinked app"), "{stderr}");
    assert_eq!(output, "42 15 2\n");

    let line = write_base("40", "location()");
    assert_eq!(build().1, format!("{} 15 2\n", 40 + line));
    let line = write_base("40\n+ 1", "location()");
    let (stderr, output) = build();
    assert!(stderr.contains("Compiling app"), "{stderr}");
    assert_eq!(output, format!("{} 15 2\n", 41 + line));
}

fn executable(root: &Path) -> PathBuf {
    root.join("target/flux/debug/app")
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_reuses_declarations_until_a_signature_constant_changes() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-declarations"));
    let root = scratch.path();
    for directory in ["src", "base/src", "leaf/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nbase={path='base'}\n",
    );
    write(
        "base/Cargo.toml",
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n",
    );
    write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base']\n\
         [[package]]\nname='base'\nversion='0.1.0'\ndependencies=['leaf']\n\
         [[package]]\nname='leaf'\nversion='0.1.0'\n",
    );
    write("leaf/src/lib.rs", "pub const SIZE: usize = 1;\n");
    write(
        "src/main.rs",
        "fn main() { println!(\"{}\", base::fixed()[0]); }\n",
    );
    let source = |size, value| {
        write(
            "base/src/lib.rs",
            &format!(
                "const SIZE: usize = leaf::SIZE + {size};\n\
                 fn values() -> [u8; SIZE] {{ [{value:<10}; SIZE] }}\n\
                 pub fn fixed() -> [u8; 1] {{ values() }}\n"
            ),
        );
    };
    let socket = std::env::temp_dir().join(format!("fxdecl-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENT_CHECKED_DECLARATIONS", "1"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = |local| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j2", "--jit", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        if local {
            command.env("FLUX_DAEMON", "0");
        }
        let result = support::process::run(&mut command, root, "build", Duration::from_secs(120))
            .completed();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
        (result.status.success(), stderr)
    };
    source(0, "0");
    assert!(check_with_environment(root, &socket, false, &environment).0);
    assert!(build(false).0);

    source(0, "1");
    assert!(check_with_environment(root, &socket, false, &environment).0);
    assert!(build(false).0);

    source(0, "2");
    let (ok, stderr) = build(false);
    assert!(
        ok && stderr.contains("reused resolved source signatures for base"),
        "{stderr}"
    );
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"2\n");

    for (size, value) in [(0, "false"), (1, "2")] {
        source(size, value);
        let (ok, warm) = build(false);
        let (cold_ok, cold) = build(true);
        assert!(
            !ok && !cold_ok
                && warm.contains("mismatched types")
                && cold.contains("mismatched types"),
            "warm build:\n{warm}\ncold build:\n{cold}"
        );
        assert_eq!(
            warm.contains("reused resolved source signatures for base"),
            size == 0,
            "{warm}"
        );
    }
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_reuses_a_checked_library_with_only_builtins() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-checked-builtins"));
    let root = scratch.path();
    package(root);
    let socket = std::env::temp_dir().join(format!("fxbi-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_BACKEND_UNITS", "1"),
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_BUILD", "1"),
        ("FLUX_EXPERIMENT_CHECKED_DECLARATIONS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_INTERFACE_REUSE", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_ROOTS", "1"),
        ("FLUX_EXPERIMENT_DIRECT_BUILTIN_ROOTS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_COLLECTION", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_IR_REUSE", "1"),
        ("FLUX_EXPERIMENT_REUSE_LIBRARY_ANALYSIS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_NATIVE_REUSE", "1"),
        ("FLUX_EXPERIMENT_PIPELINE_ENCODING", "1"),
        ("FLUX_EXPERIMENT_OVERLAP_STABLE_METADATA", "1"),
    ];
    let reused_ir = "reused the lowered library after checking the edited function";
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let library = root.join("base/src/lib.rs");
    for value in [11, 12, 13] {
        std::fs::write(
            &library,
            format!(
                "fn edited() -> u32 {{ {value} }}\n\
                 pub fn value() -> u32 {{ vec![edited(), 0].iter().sum() }}\n\
                 pub fn add_one(x: u32) -> u32 {{ x + 1 }}\n\
                 pub fn generic<T: Into<u32>>(x: T) -> u32 {{ x.into() }}\n"
            ),
        )
        .unwrap();
        let (ok, checked) = check_with_environment(root, &socket, false, &environment);
        assert!(ok, "{checked}");
        let (built, output) = build_with_environment(root, &socket, false, &environment);
        assert_eq!(output, format!("{value} 5 2\n"));
        if value == 11 {
            assert!(built.contains("library object requirements:"), "{built}");
        }
        if value == 13 {
            assert!(
                built.contains("reused build dependencies for base"),
                "{built}"
            );
            assert!(built.contains("reused checked crate for base"), "{built}");
            assert!(built.contains("reused native library roots"), "{built}");
            assert!(built.contains("reused library monomorphization"), "{built}");
            assert!(built.contains(reused_ir), "{built}");
            assert!(built.contains("overlapped library metadata"), "{built}");
            assert!(!built.contains("Metadata ready base"), "{built}");
        }
    }
    let source = std::fs::read_to_string(&library).unwrap();
    // Adding a call changes the edited function's dependencies.
    std::fs::write(&library, source.replace("{ 13 }", "{ add_one(13) }")).unwrap();
    let (ok, checked) = check_with_environment(root, &socket, false, &environment);
    assert!(ok, "{checked}");
    let (built, output) = build_with_environment(root, &socket, false, &environment);
    assert!(!built.contains(reused_ir), "{built}");
    assert_eq!(output, "14 5 2\n");
    std::fs::write(&library, source.replace("value()", "value(_x: u32)")).unwrap();
    let (ok, checked) = check_with_environment(root, &socket, false, &environment);
    assert!(
        !ok && checked.contains("this function takes 1 argument"),
        "{checked}"
    );
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_reuses_checked_library_for_a_private_body_edit() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-checked-build"));
    let root = scratch.path();
    for directory in ["src", "base/src", "leaf/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='leaf'}\n\
         [workspace]\nmembers=['base','leaf']\n",
    );
    write(
        "base/Cargo.toml",
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nbase={path='../base'}\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['leaf']\n\
         [[package]]\nname='base'\nversion='0.1.0'\n\
         [[package]]\nname='leaf'\nversion='0.1.0'\ndependencies=['base']\n",
    );
    write(
        "base/src/lib.rs",
        "pub fn add<T: Into<u32>>(x: T) -> u32 { x.into() + 1 }\n",
    );
    write(
        "src/main.rs",
        "fn main() { println!(\"{} {}\", leaf::value(), leaf::line()); }\n",
    );
    write(
        "leaf/src/stable.rs",
        "pub fn pass(value: u32) -> u32 { value }\n",
    );
    let edit_body = |body: &str, blank: &str| {
        write(
            "leaf/src/lib.rs",
            &format!(
                "fn edited() -> u32 {{ {body:40} }}\n\
             pub fn value() -> u32 {{ stable::pass(edited()) + add(8u8) }}\n\
             #[track_caller]\nfn caller() -> u32 {{ Location::caller().line() }}\n\
             {blank}pub fn line() -> u32 {{ caller() }}\n\
             pub fn lifetime_probe<'a>(value: &'a u32) -> &'a u32 {{ value }}\n\
             mod stable;\nuse base::add;\nuse std::panic::Location;\n"
            ),
        );
    };
    let edit = |value: &str, blank: &str| {
        edit_body(&format!("let run = |n: u32| n    ; run({value})"), blank);
    };
    let socket = std::env::temp_dir().join(format!("fxb-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_BUILD", "1"),
        ("FLUX_EXPERIMENT_RELEASE_STALE_BUILD", "1"),
        ("FLUX_EXPERIMENT_WARM_PARSE", "1"),
        ("FLUX_EXPERIMENT_INDEX_SOURCE_BODIES", "1"),
        ("FLUX_EXPERIMENT_REUSE_LOWERED_BODIES", "1"),
        ("FLUX_EXPERIMENT_SKIP_RECHECKED_ROOTS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_ROOTS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_COLLECTION", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_IR_REUSE", "1"),
        ("FLUX_EXPERIMENT_REUSE_LIBRARY_ANALYSIS", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_INTERFACE_REUSE", "1"),
        ("FLUX_EXPERIMENT_RELOCATED_INTERFACE", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_NATIVE_REUSE", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_PIPELINE_ENCODING", "1"),
        ("FLUX_EXPERIMENT_OVERLAP_STABLE_METADATA", "1"),
        ("FLUX_EXPERIMENT_OBJECT_REQUIREMENTS", "1"),
        ("FLUX_EXPERIMENT_REUSE_ENCODED_DECLARATIONS", "1"),
        ("FLUX_METADATA_TIMINGS", "1"),
        ("FLUX_BACKEND_UNITS", "4"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let invoke = |args: &[&str], local| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(args)
            .args(["--offline", "-j2", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        if local {
            command.env("FLUX_DAEMON", "0");
        }
        let run = support::process::run(&mut command, root, args[0], Duration::from_secs(120))
            .completed();
        let stderr = String::from_utf8(run.stderr).unwrap();
        assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
        (run.status.success(), stderr)
    };
    let build = ["build", "--jit"];
    let reused = "reused checked crate for leaf";
    let reused_interface = "reused library interface for leaf";
    let reused_roots = "reused reachability inputs after checking the edited function";
    let reused_collection = "reused monomorphization inputs after checking the edited function";
    let reused_requirements = "metadata timing: reused object requirements:";
    let reused_signatures = "metadata timing: reused encoded signatures:";
    let reused_summary = "metadata timing: reused encoded function summary:";
    edit("41", "");
    assert!(invoke(&build, false).0);
    std::thread::sleep(Duration::from_millis(2100));
    edit("42", "");
    assert!(invoke(&build, false).0);
    edit("43", "");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && stderr.contains(reused), "{stderr}");
    assert!(
        stderr.contains("used retained imported call targets for leaf"),
        "{stderr}"
    );
    assert!(
        stderr.contains("reused 1 lowered function bodies for leaf"),
        "{stderr}"
    );
    assert!(
        stderr.contains("library freshness preflight: 1 fresh"),
        "{stderr}"
    );
    assert!(
        stderr.contains("reused library freshness proof"),
        "{stderr}"
    );
    assert!(stderr.contains(reused_signatures), "{stderr}");
    assert!(stderr.contains(reused_summary), "{stderr}");
    assert!(stderr.contains(reused_interface), "{stderr}");
    assert!(stderr.contains(reused_roots), "{stderr}");
    assert!(stderr.contains(reused_collection), "{stderr}");
    assert!(stderr.contains("overlapped library metadata"), "{stderr}");
    assert!(!stderr.contains("Metadata ready leaf"), "{stderr}");
    assert!(stderr.contains("reused the lowered library"), "{stderr}");
    assert!(
        stderr.contains("reused the backend unit placement"),
        "{stderr}"
    );
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"52 5\n");

    // Moving a caller site after the edited function requires new native
    // code, even when the checked bodies can be reused.
    edit_body("let run = |n: u32| n    ; run(43)\n    + 1", "");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && stderr.contains(reused), "{stderr}");
    assert!(!stderr.contains(reused_signatures), "{stderr}");
    assert!(stderr.contains(reused_summary), "{stderr}");
    assert!(!stderr.contains(reused_interface), "{stderr}");
    assert!(!stderr.contains("reused the lowered library"), "{stderr}");
    assert!(stderr.contains("Metadata ready leaf"), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"53 6\n");

    edit_body("let run = |n: u32| n + 2; run(43)", "");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && !stderr.contains(reused_interface), "{stderr}");
    assert!(!stderr.contains("reused the lowered library"), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"54 5\n");

    edit("44", "\n");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && !stderr.contains(reused), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"53 6\n");

    edit_body("base::add(21u8)", "\n");
    assert!(invoke(&build, false).0);
    edit_body("base::add(20u8)", "\n");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && stderr.contains(reused_interface), "{stderr}");
    assert!(stderr.contains(reused_requirements), "{stderr}");

    // The callee stays the same, but the executable needs a new instance.
    edit_body("base::add(1u16)", "\n");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && stderr.contains(reused), "{stderr}");
    assert!(stderr.contains(reused_interface), "{stderr}");
    assert!(!stderr.contains(reused_requirements), "{stderr}");
    assert!(!stderr.contains(reused_roots), "{stderr}");
    assert!(!stderr.contains(reused_collection), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"11 6\n");

    let added = "pub fn added() -> u32 { 3 }\n";
    let leaf = std::fs::read_to_string(root.join("leaf/src/lib.rs")).unwrap();
    write("leaf/src/lib.rs", &(leaf + added));
    let (ok, stderr) = invoke(&build, false);
    assert!(
        ok && stderr.contains("released incompatible checked build for leaf"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("lowered function bodies for leaf"),
        "{stderr}"
    );
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"11 6\n");

    edit("true", "\n");
    let invalid = std::fs::read_to_string(root.join("leaf/src/lib.rs")).unwrap();
    write("leaf/src/lib.rs", &(invalid + added));
    for cold in [false, true] {
        let (ok, stderr) = invoke(&build, cold);
        assert!(
            !ok && stderr.contains("mismatched types") && !stderr.contains(reused),
            "{stderr}"
        );
        if !cold {
            assert!(
                stderr.contains("reused 1 lowered function bodies for leaf"),
                "{stderr}"
            );
        }
    }

    let edit_abi = |callback, argument, value: &str| {
        let source = r#"#[repr(C)]
struct Good { number: u32 }
struct Bad_ { number: u32 }
fn edited(_yes: Option<extern "C" fn(Good)>, _bad: Option<extern "C" fn(Bad_)>, _one: Good, _two: Bad_) -> u32 {
    if let Some(call) = CALLBACK { call(ARGUMENT); }
    VALUE
}
pub fn value() -> u32 {
    let one = Good { number: 0 };
    let two = Bad_ { number: 0 };
    let sum = one.number + two.number;
    edited(None, None, one, two) + sum
}
pub fn line() -> u32 { 6 }
"#;
        write(
            "leaf/src/lib.rs",
            &source
                .replace("CALLBACK", callback)
                .replace("ARGUMENT", argument)
                .replace("VALUE", value),
        );
    };
    edit_abi("_yes", "_one", "41");
    assert!(invoke(&build, false).0);
    edit_abi("_yes", "_one", "42");
    let abi_reused = "rechecked C ABI call sites in the edited function";
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && stderr.contains(abi_reused), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"42 6\n");

    // The changed argument type needs a fresh instance collection.
    edit_abi("_bad", "_two", "42");
    for cold in [false, true] {
        let (ok, stderr) = invoke(&build, cold);
        assert!(!ok && !stderr.contains(abi_reused), "{stderr}");
        assert!(
            stderr.contains("this type layout in the C ABI is not supported yet"),
            "{stderr}"
        );
    }

    let edit_before_borrowed = |body: &str, line: &str| {
        write(
            "leaf/src/lib.rs",
            &format!(
                "fn by_ref<T>(n: &T) -> &T {{ n }}\n\
                 fn edited() -> u32 {{ {body} }}\n\
                 pub fn value() -> u32 {{ edited() + base::add(8u8) }}\n\
                 pub fn line() -> u32 {{ {line} }}\n\
                 fn borrowed(n: &u32) -> &u32 {{ by_ref::<u32>(n) }}\n"
            ),
        );
    };
    let borrow = "let n = 6; *borrowed(&n)";
    edit_before_borrowed("40", borrow);
    assert!(invoke(&build, false).0);
    edit_before_borrowed("41", borrow);
    assert!(invoke(&build, false).0);
    for (body, expected) in [
        ("41\n    + 1", b"51 6\n"),
        ("41", b"50 6\n"),
        ("41 ", b"50 6\n"),
    ] {
        edit_before_borrowed(body, borrow);
        let (ok, stderr) = invoke(&build, false);
        assert!(ok && stderr.contains(reused), "{stderr}");
        assert!(stderr.contains(reused_interface), "{stderr}");
        assert!(stderr.contains("reused the lowered library"), "{stderr}");
        let run = Command::new(executable(root)).output().unwrap();
        assert!(run.status.success());
        assert_eq!(run.stdout, expected);
    }

    edit_before_borrowed("41", "line!()");
    assert!(invoke(&build, false).0);
    edit_before_borrowed("41\n    + 1", "line!()");
    let (ok, stderr) = invoke(&build, false);
    assert!(ok && !stderr.contains(reused), "{stderr}");
    let run = Command::new(executable(root)).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"51 5\n");

    // The old leaf archive still matches the old base archive. A source
    // change in base must keep both libraries in dependency order.
    write(
        "base/src/lib.rs",
        "pub fn add<T: Into<u32>>(_: T) -> bool { true }\n",
    );
    let (ok, stderr) = invoke(&build, false);
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    assert!(
        stderr.contains("library freshness preflight: 0 fresh"),
        "{stderr}"
    );
    assert_eq!(
        Command::new(executable(root)).output().unwrap().stdout,
        b"51 5\n"
    );
}

fn check(root: &Path, socket: &Path, local: bool) -> (bool, String) {
    check_with_environment(root, socket, local, &[])
}

fn check_with_environment(
    root: &Path,
    socket: &Path,
    local: bool,
    environment: &[(&str, &str)],
) -> (bool, String) {
    check_with_args(root, socket, local, environment, 2, &[])
}

fn check_with_args(
    root: &Path,
    socket: &Path,
    local: bool,
    environment: &[(&str, &str)],
    jobs: usize,
    args: &[&str],
) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["check", "--offline", "--timings", "--jobs"])
        .arg(jobs.to_string())
        .args(args)
        .current_dir(root)
        .envs(environment.iter().copied())
        .env("FLUX_DAEMON_SOCKET", socket);
    if local {
        command.env("FLUX_DAEMON", "0");
    }
    let output =
        support::process::run(&mut command, root, "check", Duration::from_secs(120)).completed();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!stderr.contains("not using the flux daemon"), "{stderr}");
    (output.status.success(), stderr)
}

/// How many instances the build reused, and how many it lowered in all.
fn reused(stderr: &str) -> (usize, usize) {
    let line = stderr
        .lines()
        .find_map(|line| line.strip_prefix("lowering reused "))
        .unwrap_or_else(|| panic!("no reuse line:\n{stderr}"));
    let (reused, total) = line.trim_end_matches(" instances").split_once('/').unwrap();
    (reused.parse().unwrap(), total.parse().unwrap())
}

/// A program this small compiles as one module unless it asks for units,
/// and only a program in units keeps lowering summaries.
const UNITS: &[(&str, &str)] = &[("FLUX_BACKEND_UNITS", "4")];

/// Builds `app` again without the daemon, in the `environment` of the
/// daemon's build, and checks that the executable is the same.
fn matches_local_build(root: &Path, socket: &Path, environment: &[(&str, &str)]) {
    let daemon = std::fs::read(executable(root)).unwrap();
    let mut record = executable(root).into_os_string();
    record.push(".fresh.json");
    std::fs::remove_file(record).unwrap();
    let (stderr, _) = build_with_environment(root, socket, true, environment);
    assert!(stderr.contains("Compiling app"), "{stderr}");
    assert!(
        daemon == std::fs::read(executable(root)).unwrap(),
        "the daemon's executable differs from a local build"
    );
}

#[test]
fn daemon_reuses_unchanged_instances() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-reuse"));
    let root = scratch.path();
    package(root);
    base(root, "add_one(0)", 10);
    // Socket paths are limited to about 100 bytes.
    let socket = std::env::temp_dir().join(format!("fxd-{}.sock", std::process::id()));
    // A background build could find the edits below first.
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, UNITS);
    let build = |root, socket| build_with_environment(root, socket, false, UNITS);

    let (stderr, output) = build(root, &socket);
    assert_eq!(output, "1 15 2\n");
    assert_eq!(reused(&stderr).0, 0, "{stderr}");

    // A body edit in a dependency lowers that body again, and of the rest
    // only what the units that compile hold.
    base(root, "add_one(2)", 10);
    let (stderr, output) = build(root, &socket);
    assert_eq!(output, "3 15 2\n");
    let (reused, total) = reused(&stderr);
    assert!(0 < reused && reused < total, "{stderr}");
    assert!(stderr.contains(" summarized definitions"), "{stderr}");
    matches_local_build(root, &socket, UNITS);

    // So does one of a generic function, whose instances are its body's.
    base(root, "add_one(2)", 20);
    let (stderr, output) = build(root, &socket);
    assert_eq!(output, "3 25 2\n");
    let (reused, total) = self::reused(&stderr);
    assert!(0 < reused && reused < total, "{stderr}");
    matches_local_build(root, &socket, UNITS);

    // Nothing can read an item that was not there. It moves the others.
    base(root, "add_one(2) }\npub fn unused() -> u32 { 0", 20);
    let (stderr, output) = build(root, &socket);
    assert_eq!(output, "3 25 2\n");
    let (reused, total) = self::reused(&stderr);
    assert!(0 < reused && reused < total, "{stderr}");
    matches_local_build(root, &socket, UNITS);

    // Only the instances of its crate and of dependents can read one that was.
    base(root, "add_one(2) }\npub fn unused() -> u64 { 0", 20);
    let (stderr, output) = build(root, &socket);
    assert_eq!(output, "3 25 2\n");
    let (reused, total) = self::reused(&stderr);
    assert!(0 < reused && reused < total, "{stderr}");
    matches_local_build(root, &socket, UNITS);

    // Taking `add_one`'s address changes its convention, which `main`'s call
    // to it uses, though no interface changes.
    base(root, "let f: fn(u32) -> u32 = add_one; f(2)", 20);
    let (_, output) = build(root, &socket);
    assert_eq!(output, "3 25 2\n");
    matches_local_build(root, &socket, UNITS);
}

#[test]
fn daemon_check_reuses_exact_dependency_metadata() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-check"));
    let root = scratch.path();
    package(root);
    let socket = std::env::temp_dir().join(format!("fxc-{}.sock", std::process::id()));
    let environment = [("FLUX_EXPERIMENT_COLD_CHECK_RETENTION", "1")];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let dependency = |length, value| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!("pub const fn length() -> usize {{ {length} }}\npub fn value() -> u32 {{ {value} }}\n"),
        )
        .unwrap();
    };
    let source = |suffix: &str| {
        std::fs::write(
            root.join("src/main.rs"),
            format!("fn main() {{ let _: [(); 2] = [(); base::length()]; {suffix} }}\n"),
        )
        .unwrap();
    };
    let check = |local| check_with_environment(root, &socket, local, &environment);
    let reuse = "reused check dependencies for app";

    dependency(2, 0);
    source("");
    let (ok, stderr) = check(false);
    assert!(ok && !stderr.contains(reuse), "{stderr}");
    source("let _ = base::value();");
    let (ok, stderr) = check(false);
    assert!(ok && stderr.contains(reuse), "{stderr}");

    let output = root.join("target/flux/debug/check-abort-app");
    let cached = std::fs::read(&output).unwrap();
    std::fs::remove_file(&output).unwrap();
    let (ok, stderr) = check(true);
    assert!(ok && stderr.contains("Checking app"), "{stderr}");
    assert!(
        cached == std::fs::read(&output).unwrap(),
        "checked artifacts differ"
    );

    // Even an edit that preserves the published interface changes the
    // artifact payload. Neither MIR nor its remapped IDs are reused.
    dependency(2, 1);
    source("let _ = base::value() + 1;");
    let (ok, stderr) = check(false);
    assert!(
        ok && stderr.contains("Checking app") && !stderr.contains(reuse),
        "{stderr}"
    );

    dependency(3, 1);
    let (ok, stderr) = check(false);
    assert!(
        !ok && !stderr.contains(reuse) && stderr.contains("mismatched types"),
        "{stderr}"
    );
    dependency(2, 1);
    let (ok, stderr) = check(false);
    assert!(ok, "{stderr}");
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_build_extends_the_package_library_dependency_prefix() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-native-prefix"));
    let root = scratch.path();
    package(root);
    let socket = std::env::temp_dir().join(format!("fxnp-{}.sock", std::process::id()));
    let environment = [
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "1"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_PROMOTE_CHECKED_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_CHECKED_EXECUTABLE", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_REUSE_NATIVE_PREFIX", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = |jobs: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "--bin", "app", "--timings", jobs])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        let run = support::process::run(&mut command, root, "build", Duration::from_secs(120))
            .completed();
        let log = String::from_utf8_lossy(&run.stderr).into_owned();
        assert!(!log.contains("not using the flux daemon"), "{log}");
        (run.status.success(), log)
    };
    let edit = |params: &str, expr: &str, args: &str| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!("pub fn value({params}) -> u32 {{ {expr} }}\n"),
        )
        .unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            format!(
                "pub fn sum() -> u32 {{ vec![base::value({args}), 3].iter().map(|n| *n).sum() }}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            format!("fn main() {{ println!(\"{{}}\", app::sum() + base::value({args})); }}\n"),
        )
        .unwrap();
    };
    let verify = |jobs, expected: &[u8]| {
        let (ok, log) = build(jobs);
        assert!(ok, "{log}");
        let run = Command::new(executable(root)).output().unwrap();
        support::oracle::success(&run, "app");
        assert_eq!(run.stdout, expected);
        log
    };
    edit("", "4", "");
    let (ok, log) = check_with_args(root, &socket, false, &environment, 1, &["--bin", "app"]);
    assert!(ok, "{log}");
    let initial = verify("-j1", b"11\n");
    let hit = "reused 1 native dependency archives for app";
    assert!(!initial.contains(hit), "{initial}");

    // Both consumers must see the new arity, and the link must use the
    // replacement object even when the dependency symbol is unchanged.
    edit("n: u32", "n + 7", "2");
    let edited = verify("-j1", b"21\n");
    assert!(edited.contains(hit), "{edited}");
    edit("n: u32", "n + 8", "3");
    verify("-j8", b"25\n");
    let good = std::fs::read(executable(root)).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() { base::value(); }\n").unwrap();
    let (ok, log) = build("-j2");
    assert!(!ok && log.contains("takes 1 argument"), "{log}");
    assert_eq!(std::fs::read(executable(root)).unwrap(), good);
}

#[test]
fn daemon_check_extends_the_package_library_dependency_prefix() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-check-prefix"));
    let root = scratch.path();
    package(root);
    let socket = std::env::temp_dir().join(format!("fxp-{}.sock", std::process::id()));
    let environment = [("FLUX_EXPERIMENT_REUSE_CHECK_PREFIX", "1")];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    std::fs::write(
        root.join("src/lib.rs"),
        "pub const fn length() -> usize { base::length() }\n",
    )
    .unwrap();
    let dependency = |length| {
        std::fs::write(
            root.join("base/src/lib.rs"),
            format!("pub const fn length() -> usize {{ {length} }}\n"),
        )
        .unwrap();
    };
    let consumer = |length| {
        std::fs::write(
            root.join("src/main.rs"),
            format!("fn main() {{ let _: [(); {length}] = [(); app::length()]; }}\n"),
        )
        .unwrap();
    };
    let check = |local| check_with_args(root, &socket, local, &environment, 2, &["--bin", "app"]);

    dependency(2);
    consumer(2);
    let (ok, stderr) = check(false);
    assert!(ok, "{stderr}");

    dependency(3);
    let (ok, stderr) = check(false);
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    assert!(
        stderr.contains("reused 1 checked dependency archives for app"),
        "{stderr}"
    );
    let (ok, stderr) = check(true);
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");

    dependency(4);
    consumer(4);
    let (ok, stderr) = check(false);
    assert!(
        ok && stderr.contains("reused 1 checked dependency archives for app"),
        "{stderr}"
    );
    let archive = root.join("target/flux/debug/check-abort-app");
    let cached = std::fs::read(&archive).unwrap();
    std::fs::remove_file(&archive).unwrap();
    let (ok, stderr) = check(true);
    assert!(ok, "{stderr}");
    assert_eq!(
        cached,
        std::fs::read(&archive).unwrap(),
        "checked archives differ"
    );
}

#[test]
fn daemon_check_reuses_unchanged_function_inference() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-functions"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxf-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let source = |body: &str| {
        std::fs::write(
            root.join("src/main.rs"),
            format!(
                "mod helpers;\nfn main() {{ let _: u32 = helpers::value(); \
                 let _: [(); 2] = [(); helpers::N]; let _ = helpers::with_closure(); {body} }}\n"
            ),
        )
        .unwrap();
    };
    let helpers = |ty: &str, n: u32| {
        std::fs::write(
            root.join("src/helpers.rs"),
            format!(
                "pub const N: usize = {n};\npub fn value() -> {ty} {{ 1 }}\n\
                 pub fn length() -> usize {{ include!(\"length.txt\") }}\n\
                 pub fn with_closure() -> u32 {{ let x = 4u32; let read = || x; read() }}\n\
                 #[expect(overflowing_literals)] pub fn lint() -> u8 {{ 256 }}\n"
            ),
        )
        .unwrap();
    };
    let length = root.join("src/length.txt");
    std::fs::write(&length, "2").unwrap();
    helpers("u32", 2);
    let check = |local| check(root, &socket, local);
    let reused = |stderr: &str| {
        let line = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("reused "))
            .find_map(|line| line.strip_suffix(" function inference results for app"))
            .unwrap_or_else(|| panic!("no function inference timing:\n{stderr}"));
        line.parse::<usize>().unwrap()
    };

    source("");
    let (ok, stderr) = check(false);
    assert!(ok && reused(&stderr) == 0, "{stderr}");
    source("let _ = helpers::length();");
    let (ok, stderr) = check(false);
    assert!(ok && reused(&stderr) >= 1, "{stderr}");
    let reused_mir = |stderr: &str| {
        stderr
            .lines()
            .filter_map(|line| line.strip_prefix("reused "))
            .find_map(|line| line.strip_suffix(" checked MIR bodies for app"))
            .and_then(|count| count.parse::<usize>().ok())
            .unwrap_or_else(|| panic!("no checked MIR timing:\n{stderr}"))
    };
    assert!(reused_mir(&stderr) >= 2, "{stderr}");
    assert!(
        !stderr.contains("this lint expectation is unfulfilled"),
        "{stderr}"
    );
    let output = root.join("target/flux/debug/check-abort-app");
    let cached = std::fs::read(&output).unwrap();
    std::fs::remove_file(&output).unwrap();
    let (ok, stderr) = check(true);
    assert!(ok && stderr.contains("Checking app"), "{stderr}");
    assert!(
        cached == std::fs::read(&output).unwrap(),
        "checked artifacts differ"
    );
    let (stderr, _) = build(root, &socket, false);
    assert!(reused_mir(&stderr) >= 2, "{stderr}");
    matches_local_build(root, &socket, &[]);

    source("let _: u32 = false;");
    let (ok, stderr) = check(false);
    assert!(
        !ok && reused(&stderr) >= 1 && stderr.contains("mismatched types"),
        "{stderr}"
    );
    source("let mut x = 0; let r = &x; x = 1; let _ = *r;");
    let (ok, stderr) = check(false);
    assert!(
        !ok && reused(&stderr) >= 1 && stderr.contains("because it is borrowed"),
        "{stderr}"
    );
    source("let _ = helpers::length() + 1;");
    let (ok, stderr) = check(false);
    assert!(ok && reused(&stderr) >= 1, "{stderr}");

    // Changing a signature can invalidate an otherwise unchanged caller.
    helpers("u8", 2);
    let (ok, stderr) = check(false);
    assert!(
        !ok && reused(&stderr) == 0 && stderr.contains("mismatched types"),
        "{stderr}"
    );
    helpers("u32", 3);
    let (ok, stderr) = check(false);
    assert!(
        !ok && reused(&stderr) == 0 && stderr.contains("mismatched types"),
        "{stderr}"
    );
    helpers("u32", 2);
    std::fs::write(&length, "false").unwrap();
    let (ok, stderr) = check(false);
    assert!(
        !ok && reused(&stderr) == 0 && stderr.contains("mismatched types"),
        "{stderr}"
    );
}

/// A macro statement gives its block a module, in case the macro declares
/// items. Editing such a function keeps the other functions' results unless
/// the block does declare something.
#[test]
fn daemon_check_reuses_inference_beside_an_edited_macro_statement() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-macro-statement"));
    let root = scratch.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Cargo.lock"),
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/helpers.rs"),
        "pub fn value() -> u32 { 1 }\npub fn twice() -> u32 { value() * 2 }\n",
    )
    .unwrap();
    let socket = std::env::temp_dir().join(format!("fxs-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let source = |body: &str| {
        std::fs::write(
            root.join("src/main.rs"),
            format!("mod helpers;\nfn main() {{ println!(\"{{}}\", helpers::twice()); {body} }}\n"),
        )
        .unwrap();
    };
    let check = || check(root, &socket, false);
    let reused = |stderr: &str| {
        let line = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("reused "))
            .find_map(|line| line.strip_suffix(" function inference results for app"))
            .unwrap_or_else(|| panic!("no function inference timing:\n{stderr}"));
        line.parse::<usize>().unwrap()
    };

    source("");
    let (ok, stderr) = check();
    assert!(ok && reused(&stderr) == 0, "{stderr}");
    source("let _ = helpers::value();");
    let (ok, stderr) = check();
    assert!(ok && reused(&stderr) == 2, "{stderr}");
    // The edited function is inferred again, not answered from the last check.
    source("let _: bool = helpers::value();");
    let (ok, stderr) = check();
    assert!(
        !ok && reused(&stderr) == 2 && stderr.contains("mismatched types"),
        "{stderr}"
    );

    // A block that declares an item is not edited in isolation.
    source("fn inner() -> u32 { 3 } let _ = inner();");
    let (ok, stderr) = check();
    assert!(ok && reused(&stderr) == 0, "{stderr}");
    source("fn inner() -> u32 { 3 } let _ = inner() + 1;");
    let (ok, stderr) = check();
    assert!(ok && reused(&stderr) == 0, "{stderr}");
}

/// A crate that expands a host macro reads its dependencies once, and from
/// the daemon's graph, when a module other than its root changed.
#[test]
fn daemon_check_reuses_dependencies_for_an_edited_module_beside_a_host_macro() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-macro-module"));
    let root = scratch.path();
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n[lib]\nproc-macro=true\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/src/lib.rs"),
        "use proc_macro::TokenStream;\n#[proc_macro]\n\
         pub fn two(_: TokenStream) -> TokenStream { \"2\".parse().unwrap() }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "mod helpers;\nconst _: [(); 2] = [(); base::two!()];\n\
         fn main() { let _: u32 = helpers::value(); }\n",
    )
    .unwrap();
    let helpers = |value: &str| {
        std::fs::write(
            root.join("src/helpers.rs"),
            format!("pub fn value() -> u32 {{ {value} }}\n"),
        )
        .unwrap();
    };
    let socket = std::env::temp_dir().join(format!("fxe-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    let check = |local| check(root, &socket, local);
    let from_graph = |stderr: &str| stderr.contains("reused check dependencies for app");
    let twice = |stderr: &str| stderr.contains("deferred dependency IR");

    helpers("1");
    let (ok, stderr) = check(false);
    assert!(ok && !from_graph(&stderr), "{stderr}");
    helpers("2");
    let (ok, stderr) = check(false);
    assert!(ok && from_graph(&stderr) && !twice(&stderr), "{stderr}");
    // The graph is reused, the edited module is not.
    helpers("false");
    let (ok, stderr) = check(false);
    assert!(
        !ok && from_graph(&stderr) && stderr.contains("mismatched types"),
        "{stderr}"
    );
    helpers("3");
    let (ok, stderr) = check(true);
    assert!(ok && !twice(&stderr), "{stderr}");
}

#[test]
fn daemon_rechecks_sources_regenerated_by_a_host() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-generated"));
    let root = scratch.path();
    package(root);
    let write = |path: &str, source: &str| std::fs::write(root.join(path), source).unwrap();
    write(
        "build.rs",
        r#"fn main() {
    println!("cargo:rerun-if-changed=generated.in");
    println!("cargo::warning=generating source");
    let source = std::fs::read_to_string("generated.in").unwrap();
    std::fs::write("src/generated.rs", source).unwrap();
}"#,
    );
    write(
        "src/main.rs",
        "mod generated; fn main() { let _: u32 = generated::value(); let _ = base::value(); }",
    );
    write("generated.in", "pub fn value() -> u32 { 1 }");
    let edit_body = |value| {
        write(
            "base/src/lib.rs",
            &format!("pub fn value() -> u32 {{ edited() }}\nfn edited() -> u32 {{ {value} }}\n"),
        );
    };
    edit_body(1);

    let socket = std::env::temp_dir().join(format!("fxg-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENT_BODY_DELTA", "1"),
        ("FLUX_EXPERIMENT_CHECK_GRAPH", "1"),
        ("FLUX_EXPERIMENT_PREFETCH_CHECK_GRAPH", "1"),
        ("FLUX_EXPERIMENT_CHECK_EDIT_STAMPS", "1"),
        ("FLUX_EXPERIMENT_CHECK_DEPENDENCY_PROOF", "1"),
        ("FLUX_EXPERIMENT_KEEP_EDITED_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_OVERLAP_CHECK_HOSTS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let check = || check_with_args(root, &socket, false, &environment, 4, &[]);
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
    edit_body(2);
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
    // The graph proof only retains archives whose stamps have settled.
    std::thread::sleep(Duration::from_millis(2100));
    edit_body(3);
    let (ok, stderr) = check();
    assert!(
        ok && stderr.contains("Checked base (edited body only)"),
        "{stderr}"
    );
    let (ok, stderr) = check();
    assert!(
        ok && stderr.contains("started check graph validation during host validation")
            && stderr.contains("used prefetched check graph proof"),
        "{stderr}"
    );

    write("generated.in", "pub fn value() -> bool { true }");
    edit_body(4);
    let (ok, stderr) = check();
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    assert!(stderr.contains("flux host app build-script"), "{stderr}");

    let check = || check_with_args(root, &socket, false, &environment, 8, &[]);
    write("generated.in", "pub fn value() -> u32 { 1 }");
    let (ok, stderr) = check();
    assert!(ok, "{stderr}");
    std::thread::sleep(Duration::from_millis(2100));
    let (ok, stderr) = check();
    let prefetched = "validated host inputs during plan validation";
    assert!(ok && stderr.contains(prefetched), "{stderr}");
    let warning = "build script warning: generating source";
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");

    let build = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j8", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        let output = support::process::run(&mut command, root, "build", Duration::from_secs(120))
            .completed();
        support::oracle::success(&output, "daemon build");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    build();
    let (ok, stderr) = check();
    assert!(ok && stderr.contains(prefetched), "{stderr}");
    let stderr = build();
    assert!(stderr.contains(prefetched), "{stderr}");
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");

    write("generated.in", "pub fn value() -> bool { true }");
    let (ok, stderr) = check();
    assert!(!ok && stderr.contains("mismatched types"), "{stderr}");
    assert!(stderr.contains("flux host app build-script"), "{stderr}");
    assert!(!stderr.contains(prefetched), "{stderr}");

    write("generated.in", "pub fn value() -> u32 { 2 }");
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    write(
        "Cargo.toml",
        &format!("{manifest}\n# Update the package plan.\n"),
    );
    let (ok, stderr) = check();
    assert!(ok && !stderr.contains(prefetched), "{stderr}");
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");

    write("Cargo.toml", "invalid manifest\n");
    let (ok, stderr) = check();
    assert!(!stderr.contains(warning), "{stderr}");
    assert!(
        !ok && stderr.contains("invalid") && !stderr.contains(prefetched),
        "{stderr}"
    );
}

#[test]
fn daemon_check_restores_macro_hosts_on_a_cache_hit() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-check-macro"));
    let root = scratch.path();
    package(root);
    std::fs::write(
        root.join("base/Cargo.toml"),
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\nbuild=false\n[lib]\nproc-macro=true\n",
    )
    .unwrap();
    std::fs::write(
        root.join("base/src/lib.rs"),
        r#"
use proc_macro::TokenStream;
use std::sync::atomic::{AtomicUsize, Ordering};
static CALLS: AtomicUsize = AtomicUsize::new(0);

#[proc_macro]
pub fn length(_: TokenStream) -> TokenStream {
    let text = if CALLS.fetch_add(1, Ordering::Relaxed) == 0 { "2" } else { "3" };
    text.parse().unwrap()
}
"#,
    )
    .unwrap();
    let script = |cfg| {
        std::fs::write(
            root.join("build.rs"),
            format!(
                "fn main() {{ println!(\"cargo:rerun-if-changed=build.rs\"); println!(\"cargo:rustc-cfg={cfg}\"); }}"
            ),
        )
        .unwrap();
    };
    script("original");
    let socket = std::env::temp_dir().join(format!("fxm-{}.sock", std::process::id()));
    let environment = [];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    for value in [1, 2] {
        std::fs::write(
            root.join("src/main.rs"),
            format!(
                "const _: [(); 2] = [(); base::length!()]; #[cfg(not(original))] compile_error!(\"missing script cfg\"); fn main() {{ let _ = {value}; }}\n"
            ),
        )
        .unwrap();
        let (ok, stderr) = check_with_environment(root, &socket, false, &environment);
        assert!(ok, "{stderr}");
        assert_eq!(
            stderr.contains("reused check dependencies for app"),
            value == 2,
            "{stderr}"
        );
        if value == 2 {
            assert!(stderr.contains("fresh build-script host app"), "{stderr}");
            assert!(stderr.contains("fresh proc-macro host base"), "{stderr}");
            assert!(
                stderr.contains("reused native check host inputs"),
                "{stderr}"
            );
        } else {
            // Let the manifest stamps settle so the next check reuses this plan.
            std::thread::sleep(Duration::from_millis(2100));
        }
    }
    let build = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j2", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        support::process::run(
            &mut command,
            root,
            "build after a warm check",
            Duration::from_secs(120),
        )
        .completed()
    };
    let output = build();
    support::oracle::success(&output, "build after a warm check");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("reused native build host inputs"),
        "{stderr}"
    );

    script("edited_for_build");
    let output = build();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("missing script cfg"),
        "{stderr}"
    );
    assert!(stderr.contains("flux host app build-script"), "{stderr}");
    assert!(
        !stderr.contains("reused native build host inputs"),
        "{stderr}"
    );

    script("edited");
    let (ok, stderr) = check_with_environment(root, &socket, false, &environment);
    assert!(!ok && stderr.contains("missing script cfg"), "{stderr}");
    assert!(stderr.contains("flux host app build-script"), "{stderr}");
    assert!(
        !stderr.contains("reused native check host inputs"),
        "{stderr}"
    );

    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["check", "--offline", "-j2"])
        .current_dir(root)
        .envs(environment)
        .env("FLUX_DAEMON_SOCKET", &socket)
        .env("FLUX_TEST_CHANGED_CHECK_ENVIRONMENT", "1");
    let output = support::process::run(
        &mut command,
        root,
        "check with a different environment",
        Duration::from_secs(120),
    )
    .completed();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("missing script cfg"), "{stderr}");
    assert_eq!(
        stderr.matches("not using the flux daemon").count(),
        1,
        "{stderr}"
    );

    script("original");
    let check = || check_with_args(root, &socket, false, &environment, 8, &[]);
    assert!(check().0);
    std::thread::sleep(Duration::from_millis(2100));
    let (ok, stderr) = check();
    assert!(
        ok && stderr.contains("validated host inputs during plan validation"),
        "{stderr}"
    );
    assert!(check().0);

    // The warm host key covers the exact export catalog used to generate
    // the runner. Removing that catalog must cause the host to be regenerated.
    let exports = std::fs::read_dir(root.join("target/flux/native-host"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("host.host-exports.json"))
        .find(|path| path.is_file())
        .expect("macro host export catalog");
    std::fs::remove_file(&exports).unwrap();
    let (ok, stderr) = check();
    assert!(
        ok && stderr.contains("flux host base proc-macro"),
        "{stderr}"
    );
    assert!(exports.is_file());
}

#[test]
fn watching_daemon_builds_after_sources_change() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-watch"));
    let root = scratch.path();
    package(root);
    base(root, "add_one(0)", 10);
    let socket = std::env::temp_dir().join(format!("fxw-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), true);
    let (_, output) = build(root, &socket, false);
    assert_eq!(output, "1 15 2\n");

    // Without a request, the daemon builds the edited dependency and relinks.
    // Replacing a file can preserve both its size and its modification time.
    let modified = || {
        std::fs::metadata(executable(root))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = modified();
    let source = root.join("base/src/lib.rs");
    let original_time = source.metadata().unwrap().modified().unwrap();
    let replacement = source.with_extension("new");
    let original = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&replacement, original.replace("add_one(0)", "add_one(2)")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(original_time))
        .unwrap();
    std::fs::rename(replacement, source).unwrap();
    let start = std::time::Instant::now();
    while modified() == before {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "the daemon did not build again"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // The next build finds everything fresh and prints its own output.
    let (stderr, output) = build(root, &socket, false);
    assert_eq!(output, "3 15 2\n");
    assert!(stderr.contains("Fresh app"), "{stderr}");
    assert!(!stderr.contains("Compiling"), "{stderr}");
}

#[test]
fn daemon_reuses_a_library_independent_of_an_edited_export() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-independent-api"));
    let root = scratch.path();
    for directory in ["src", "producer/src", "middle/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nmiddle={path='middle'}\nproducer={path='producer'}\n",
    );
    write(
        "middle/Cargo.toml",
        "[package]\nname='middle'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nproducer={path='../producer'}\n",
    );
    write(
        "producer/Cargo.toml",
        "[package]\nname='producer'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['middle','producer']\n\
         [[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['producer']\n\
         [[package]]\nname='producer'\nversion='0.1.0'\n",
    );
    let producer = |parameters: &str, value: &str| {
        write(
            "producer/src/lib.rs",
            &format!(
                "pub fn other() -> u64 {{ 2 }}\npub fn measured_export({parameters}) -> u64 {{ {value} }}\n"
            ),
        );
    };
    let caller = |arguments: &str| {
        write(
            "src/main.rs",
            &format!(
                "fn main() {{ std::process::exit((producer::measured_export({arguments}) + middle::value()) as i32); }}\n"
            ),
        );
    };
    write(
        "middle/src/lib.rs",
        "const DATA: [u64; 2] = [0, 1];\npub fn value() -> u64 { producer::other() + DATA[0] }\n",
    );
    producer("", "1");
    caller("");

    let socket = std::env::temp_dir().join(format!("fxindependent-{}.sock", std::process::id()));
    let environment = [
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let invoke = |verb: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args([verb, "--offline", "-j2", "--timings"])
            .current_dir(root)
            .envs(environment)
            .env("FLUX_DAEMON_SOCKET", &socket);
        let output =
            support::process::run(&mut command, root, verb, Duration::from_secs(120)).completed();
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(!log.contains("not using the flux daemon"), "{log}");
        (output.status.success(), log)
    };
    let output = executable(root);
    let run = |code| {
        let result = Command::new(&output).output().unwrap();
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        assert!(result.stdout.is_empty() && result.stderr.is_empty());
    };
    let hit = "reused independent library middle";
    let archive_hit = "reused independent library middle from archive";
    let verify = |reuse, code| {
        for verb in ["check", "build"] {
            let (ok, log) = invoke(verb);
            assert!(ok, "{verb}: {log}");
            assert_eq!(log.contains(hit), reuse, "{verb}: {log}");
            assert_eq!(log.contains(archive_hit), reuse, "{verb}: {log}");
        }
        run(code);
    };
    let middle_archives = || {
        let mut archives = std::collections::BTreeMap::new();
        for file in std::fs::read_dir(root.join("target/flux/debug/deps")).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "flib")
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("middle-")
            {
                archives.insert(path.clone(), blake3::hash(&std::fs::read(path).unwrap()));
            }
        }
        assert_eq!(archives.len(), 2);
        archives
    };
    verify(false, 3);
    let original = middle_archives();
    producer("n: u64", "n");
    caller("7");
    verify(true, 9);
    for (path, digest) in middle_archives() {
        assert_ne!(digest, original[&path], "{}", path.display());
    }
    for verb in ["check", "build"] {
        let (ok, log) = invoke(verb);
        assert!(
            ok && log.contains("Fresh middle") && !log.contains(archive_hit),
            "{verb}: {log}"
        );
    }
    run(9);

    // A round trip must reproduce both archives. The clean check has
    // DATA's initializer MIR while the archive carries only its value.
    producer("", "1");
    caller("");
    verify(true, 3);
    assert_eq!(middle_archives(), original);
    producer("n: u64", "n");
    caller("7");
    verify(true, 9);

    let built = std::fs::read(&output).unwrap();
    producer("n: u64, m: u64", "n + m");
    for verb in ["check", "build"] {
        let (ok, log) = invoke(verb);
        assert!(
            !ok && log.contains("takes 2 arguments but 1 argument was supplied"),
            "{verb}: {log}"
        );
        assert_eq!(std::fs::read(&output).unwrap(), built);
    }
    run(9);

    write(
        "middle/src/lib.rs",
        "use producer::measured_export as measure;\n\
         pub fn value() -> u64 { producer::other() + measure(3, 4) }\n",
    );
    caller("5, 6");
    verify(false, 20);
    let built = std::fs::read(&output).unwrap();

    // The unchanged middle library calls the export through an alias.
    producer("n: u64, m: u64, k: u64", "n + m + k");
    caller("5, 6, 7");
    for verb in ["check", "build"] {
        let (ok, log) = invoke(verb);
        assert!(
            !ok && !log.contains(hit)
                && !log.contains(archive_hit)
                && log.contains("takes 3 arguments but 2 arguments were supplied"),
            "{verb}: {log}"
        );
        assert_eq!(std::fs::read(&output).unwrap(), built);
    }
    run(20);

    // The middle source stays unchanged while its observed input changes.
    write("middle/src/value.txt", "3");
    write(
        "middle/src/lib.rs",
        "pub fn value() -> u64 {\n\
             producer::other() + (include_bytes!(\"value.txt\")[0] - b'0') as u64\n\
         }\n",
    );
    verify(false, 23);
    write("middle/src/value.txt", "8");
    producer("n: u64", "n");
    caller("7");
    verify(false, 17);
}

#[test]
fn daemon_rebinds_an_independent_check_archive_with_a_host_macro() {
    let scratch =
        support::scratch::Scratch::new(std::env::temp_dir().join("flux-independent-macro"));
    let root = scratch.path();
    for directory in ["src", "base/src", "middle/src", "macros/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, source: &str| std::fs::write(root.join(path), source).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbase={path='base'}\nmiddle={path='middle'}\n",
    );
    write(
        "base/Cargo.toml",
        "[package]\nname='base'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        "middle/Cargo.toml",
        "[package]\nname='middle'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbase={path='../base'}\nmacros={path='../macros'}\n",
    );
    write(
        "macros/Cargo.toml",
        "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['base','middle']\n\
         [[package]]\nname='base'\nversion='0.1.0'\n\
         [[package]]\nname='macros'\nversion='0.1.0'\n\
         [[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['base','macros']\n",
    );
    let producer = |parameters: &str, value: &str| {
        write(
            "base/src/lib.rs",
            &format!(
                "pub fn other() -> u64 {{ 2 }}\npub fn measured_export({parameters}) -> u64 {{ {value} }}\n"
            ),
        );
    };
    let caller = |arguments: &str| {
        write(
            "src/main.rs",
            &format!(
                r#"fn main() {{ println!("{{}}", base::measured_export({arguments}) + middle::value()); }}"#
            ),
        );
    };
    let expand_to = |items: &str| {
        write(
            "macros/src/lib.rs",
            &format!(
                "extern crate proc_macro;\n#[proc_macro]\n\
                 pub fn define(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n\
                     {items:?}.parse().unwrap()\n\
                 }}\n"
            ),
        );
    };
    let middle = "macros::define!();\npub fn value() -> u64 { base::other() + generated() }\n";
    let unrelated = "fn generated() -> u64 { 1 }";
    write("middle/src/lib.rs", &format!("{middle}\n"));
    expand_to(unrelated);
    producer("", "1");
    caller("");

    let socket = std::env::temp_dir().join(format!("fxind-macro-{}.sock", std::process::id()));
    let environment = [
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let check = || check_with_environment(root, &socket, false, &environment);
    let archive_hit = "reused independent library middle from archive";
    let accept = |reuse: bool| {
        let (ok, log) = check();
        assert!(ok && log.contains(archive_hit) == reuse, "{log}");
        if reuse {
            assert!(
                log.contains("dependency changed since checking middle"),
                "{log}"
            );
        }
    };
    let reject = |diagnostic: &str| {
        let (ok, log) = check();
        assert!(
            !ok && log.contains(diagnostic) && !log.contains(archive_hit),
            "{log}"
        );
    };

    let build = |reuse: bool, expected: &str| {
        let (log, output) = build_with_environment(root, &socket, false, &environment);
        assert_eq!(output, expected);
        assert_eq!(log.contains(archive_hit), reuse, "{log}");
    };
    // A check after a build takes the libraries of the build, and has no
    // archive of its own to compare an edited dependency with.
    accept(false);
    // `middle` can start from the early metadata of a dependency that still
    // compiles. Its archive then records a checksum that no later build sees,
    // so build it again from the complete archives.
    build(false, "4\n");
    write("middle/src/lib.rs", middle);
    accept(false);
    build(false, "4\n");
    producer("n: u64", "n");
    caller("7");
    accept(true);
    build(true, "10\n");

    caller("");
    reject("takes 1 argument but 0 arguments were supplied");
    caller("7");
    accept(false);
    expand_to(r#"compile_error!("changed macro host");"#);
    reject("changed macro host");

    // The changed export is absent from the physical library source. Its
    // expansion does name it, so a later arity change must check this body.
    expand_to("fn generated() -> u64 { base::measured_export(3) }");
    accept(false);
    producer("n: u64, m: u64", "n + m");
    caller("7, 8");
    reject("takes 2 arguments but 1 argument was supplied");

    expand_to(unrelated);
    write(
        "middle/src/lib.rs",
        &format!("{middle}include!(\"observed.rs\");\n"),
    );
    write("middle/src/observed.rs", "const OBSERVED: u64 = 2;\n");
    accept(false);
    write(
        "middle/src/observed.rs",
        "compile_error!(\"changed observed file\");\n",
    );
    producer("n: u64", "n");
    caller("7");
    reject("changed observed file");
}

#[test]
#[cfg(not(debug_assertions))]
fn daemon_reuses_specializations_across_independent_library_edits() {
    let scratch = support::scratch::Scratch::new(
        std::env::temp_dir().join("flux-independent-specializations"),
    );
    let root = scratch.path();
    for directory in ["src", "producer/src", "middle/src", "bridge/src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
    write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nbridge={path='bridge'}\nproducer={path='producer'}\n",
    );
    write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['bridge','producer']\n\
         [[package]]\nname='bridge'\nversion='0.1.0'\ndependencies=['middle']\n\
         [[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['producer']\n\
         [[package]]\nname='producer'\nversion='0.1.0'\n",
    );
    for (name, dependencies) in [
        ("producer", ""),
        ("middle", "[dependencies]\nproducer={path='../producer'}\n"),
        ("bridge", "[dependencies]\nmiddle={path='../middle'}\n"),
    ] {
        write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n{dependencies}"),
        );
    }
    write(
        "middle/src/lib.rs",
        "pub fn value() -> u64 { vec![producer::other(), 2].iter().sum::<u64>() }\n\
         struct Later(u64);\n\
         pub fn later() -> u64 {\n\
             let unwrap: fn(Option<Later>) -> Later = Option::unwrap;\n\
             unwrap(Some(Later(42))).0\n\
         }\n",
    );
    write(
        "bridge/src/lib.rs",
        "pub fn value() -> u64 { middle::value() }\n\
         pub fn later() -> u64 { middle::later() }\n",
    );
    let socket = std::env::temp_dir().join(format!("fxindspec-{}.sock", std::process::id()));
    let environment = [
        ("CARGO_PROFILE_DEV_PANIC", "abort"),
        ("FLUX_BACKEND_UNITS", "1"),
        ("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff"),
        ("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_DEFER_NATIVE_CLOSURES", "1"),
        ("FLUX_EXPERIMENT_INDEPENDENT_LIBRARIES", "1"),
        ("FLUX_EXPERIMENT_INDEPENDENT_SPECIALIZATIONS", "1"),
        ("FLUX_EXPERIMENT_NATIVE_ROOT_SPLIT", "1"),
        ("FLUX_EXPERIMENT_ISOLATE_NATIVE_EDIT", "1"),
        ("FLUX_EXPERIMENT_EARLY_ROOT_SPLIT", "1"),
        ("FLUX_EXPERIMENT_LIBRARY_UNITS", "1"),
        ("FLUX_EXPERIMENT_NATIVE_BUILD_DEPENDENCIES", "1"),
        ("FLUX_EXPERIMENT_REUSE_LIBRARY_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_SINGLE_PROBE", "1"),
        ("FLUX_EXPERIMENT_SPLIT_LINK_ARCHIVES", "1"),
        ("FLUX_EXPERIMENT_STABLE_LIBRARY_SYMBOLS", "1"),
    ];
    let _daemon = Daemon::start_with_environment(root, socket.clone(), false, &environment);
    let build = |parameters, body, arguments, extra, expected| {
        write(
            "producer/src/lib.rs",
            &format!(
                "pub fn other() -> u64 {{ 2 }}\npub fn measured_export({parameters}) -> u64 {{ {body} }}\n"
            ),
        );
        write(
            "src/main.rs",
            &format!(
                "fn main() {{ println!(\"{{}}\", producer::measured_export({arguments}) + bridge::value(){extra}); }}\n"
            ),
        );
        let (log, output) = build_with_environment(root, &socket, false, &environment);
        assert_eq!(output, format!("{expected}\n"), "{log}");
        log
    };
    let lowered = "demand specialization dependency IR";
    let reused = "reused dependency specializations after a library edit";
    let verified = "verify independent specializations";
    let direct = "linked independent specializations without a probe";
    let probe = "specialization probe link";
    let independent_hit = "reused independent library middle";
    let archive_hit = "reused independent library middle from archive";
    let initial = build("", "1", "", "", 5);
    assert!(
        initial.contains(lowered) && !initial.contains(reused),
        "{initial}"
    );
    let cache = root.join("target/flux/debug/app.demand.dependency-specializations");
    let mut previous = std::fs::read(&cache).unwrap();
    for (parameters, body, arguments, expected) in [
        ("n: u64", "n", "7", 11),
        ("n: u64, m: u64", "n + m", "7, 4", 15),
    ] {
        let log = build(parameters, body, arguments, "", expected);
        assert!(
            log.contains(independent_hit) && log.contains(archive_hit),
            "{log}"
        );
        assert!(
            log.contains(verified) && log.contains(reused) && !log.contains(lowered),
            "{log}"
        );
        assert!(log.contains(direct) && !log.contains(probe), "{log}");
        let current = std::fs::read(&cache).unwrap();
        assert_ne!(&previous[..32], &current[..32]);
        assert!(previous[32..] == current[32..]);
        previous = current;
    }
    let (fresh, output) = build_with_environment(root, &socket, false, &environment);
    assert!(
        fresh.contains("Fresh middle") && !fresh.contains(archive_hit),
        "{fresh}"
    );
    assert_eq!(output, "15\n");
    // The caller still imports exactly the same names. Changing which
    // references are live can change native archive member selection.
    let repeated = build("n: u64", "n", "8", " + bridge::value()", 16);
    let restored = build("", "3", "", "", 7);
    for log in [&repeated, &restored] {
        assert!(
            log.contains(verified) && log.contains(probe) && !log.contains(direct),
            "{log}"
        );
    }
    // An unchanged library now needs a specialization that the old link discarded.
    let expanded = build(
        "n: u64, m: u64, k: u64",
        "n + m + k",
        "7, 4, 9",
        " + bridge::later()",
        66,
    );
    assert!(
        expanded.contains(independent_hit) && expanded.contains(archive_hit),
        "{expanded}"
    );
    assert!(
        !expanded.contains(reused)
            && expanded.contains(verified)
            && expanded.contains(probe)
            && expanded.contains(lowered),
        "{expanded}"
    );
    // Retain the graph key and payload digest, but damage an object.
    let mut bytes = std::fs::read(&cache).unwrap();
    bytes[64] ^= 1;
    std::fs::write(&cache, bytes).unwrap();
    let repaired = build("n: u64", "n", "9", " + bridge::later()", 55);
    assert!(
        repaired.contains(independent_hit)
            && repaired.contains(archive_hit)
            && repaired.contains(verified)
            && repaired.contains(probe)
            && repaired.contains(lowered)
            && !repaired.contains(reused),
        "{repaired}"
    );
    // Keep the generic's nominal argument and change its representation.
    let middle = std::fs::read_to_string(root.join("middle/src/lib.rs")).unwrap();
    write(
        "middle/src/lib.rs",
        &middle
            .replace("Later(u64)", "Later([u64; 3])")
            .replace("Later(42))).0", "Later([11, 22, 33]))).0[2]"),
    );
    let changed = build("", "1", "", " + bridge::later()", 38);
    assert!(
        !changed.contains(archive_hit)
            && changed.contains(verified)
            && changed.contains(probe)
            && changed.contains(lowered)
            && !changed.contains(reused),
        "{changed}"
    );
}
