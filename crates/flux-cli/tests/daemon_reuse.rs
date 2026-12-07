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
        let mut child = Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["package-driver", "daemon"])
            .args((!watching).then_some("--no-watch"))
            .env("FLUX_DAEMON_SOCKET", &socket)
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

/// Builds `app` with `--timings`, through the daemon unless `local`, and
/// returns the build's stderr and the program's output.
fn build(root: &Path, socket: &Path, local: bool) -> (String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["build", "--offline", "-j2", "--timings", "--manifest-path"])
        .arg(root.join("Cargo.toml"))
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

fn executable(root: &Path) -> PathBuf {
    root.join("target/flux/debug/app")
}

fn check(root: &Path, socket: &Path, local: bool) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .args(["check", "--offline", "-j2", "--timings"])
        .current_dir(root)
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

/// Builds `app` again without the daemon and checks that the executable is
/// the same.
fn matches_local_build(root: &Path, socket: &Path) {
    let daemon = std::fs::read(executable(root)).unwrap();
    let mut record = executable(root).into_os_string();
    record.push(".fresh.json");
    std::fs::remove_file(record).unwrap();
    let (stderr, _) = build(root, socket, true);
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
    let _daemon = Daemon::start(root, socket.clone(), false);

    let (stderr, output) = build(root, &socket, false);
    assert_eq!(output, "1 15 2\n");
    assert_eq!(reused(&stderr).0, 0, "{stderr}");

    // A body edit in a dependency lowers that body again and copies the rest.
    base(root, "add_one(2)", 10);
    let (stderr, output) = build(root, &socket, false);
    assert_eq!(output, "3 15 2\n");
    let (reused, total) = reused(&stderr);
    assert!(0 < reused && reused < total, "{stderr}");
    matches_local_build(root, &socket);

    // An interface edit changes what every instance may read.
    base(root, "add_one(2)", 20);
    let (stderr, output) = build(root, &socket, false);
    assert_eq!(output, "3 25 2\n");
    assert_eq!(self::reused(&stderr).0, 0, "{stderr}");

    // Taking `add_one`'s address changes its convention, which `main`'s call
    // to it uses, though no interface changes.
    base(root, "let f: fn(u32) -> u32 = add_one; f(2)", 20);
    let (_, output) = build(root, &socket, false);
    assert_eq!(output, "3 25 2\n");
    matches_local_build(root, &socket);
}

#[test]
fn daemon_check_reuses_exact_dependency_metadata() {
    let scratch = support::scratch::Scratch::new(std::env::temp_dir().join("flux-daemon-check"));
    let root = scratch.path();
    package(root);
    let socket = std::env::temp_dir().join(format!("fxc-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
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
    let check = |local| check(root, &socket, local);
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
                 let _: [(); 2] = [(); helpers::N]; {body} }}\n"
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
    let socket = std::env::temp_dir().join(format!("fxm-{}.sock", std::process::id()));
    let _daemon = Daemon::start(root, socket.clone(), false);
    for value in [1, 2] {
        std::fs::write(
            root.join("src/main.rs"),
            format!("const _: [(); 2] = [(); base::length!()]; fn main() {{ let _ = {value}; }}\n"),
        )
        .unwrap();
        let (ok, stderr) = check(root, &socket, false);
        assert!(ok, "{stderr}");
        assert_eq!(
            stderr.contains("reused check dependencies for app"),
            value == 2,
            "{stderr}"
        );
    }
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
    let modified = || {
        std::fs::metadata(executable(root))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = modified();
    base(root, "add_one(2)", 10);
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
