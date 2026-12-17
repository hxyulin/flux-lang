//! Native crate builds cache observed inputs and never select a rustc fallback.
#![cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
use support::scratch;
mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

struct Fixture(scratch::Scratch);
impl Fixture {
    fn new() -> Self {
        let fixture = Self(scratch::Scratch::new(
            std::env::temp_dir().join("flux-native-build"),
        ));
        fixture.write(
            "tools/rustc",
            "#!/bin/sh\necho rustc >> \"$COMPILER_TRAP\"\nexit 94\n",
        );
        fixture.write(
            "tools/cargo",
            "#!/bin/sh\necho cargo >> \"$COMPILER_TRAP\"\nexit 93\n",
        );
        use std::os::unix::fs::PermissionsExt;
        for tool in ["rustc", "cargo"] {
            std::fs::set_permissions(
                fixture.path().join("tools").join(tool),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        fixture
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    fn build(&self, args: &[&str], value: &str) -> Output {
        let mut command = self.command(args, value);
        support::process::run(&mut command, self.path(), "build", Duration::from_secs(120))
            .completed()
    }
    fn command(&self, args: &[&str], value: &str) -> Command {
        self.command_from(Path::new(env!("CARGO_BIN_EXE_flux")), args, value)
    }
    fn command_from(&self, executable: &Path, args: &[&str], value: &str) -> Command {
        self.subcommand(executable, "build", args, value)
    }
    fn subcommand(&self, executable: &Path, name: &str, args: &[&str], value: &str) -> Command {
        let mut command = self.environment(Command::new(executable), value);
        command
            .args([name, "--offline", "--manifest-path"])
            .arg(self.path().join("Cargo.toml"))
            .args(args);
        command
    }
    fn environment(&self, mut command: Command, value: &str) -> Command {
        let mut paths = vec![self.path().join("tools")];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        command
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("RUSTC", self.path().join("tools/rustc"))
            .env("CARGO", self.path().join("tools/cargo"))
            .env("CARGO_HOME", self.path().join("cache"))
            .env("COMPILER_TRAP", self.path().join("compiler-was-called"))
            .env("BUILD_VALUE", value);
        command
    }
    fn success(&self, args: &[&str], value: &str) -> String {
        let output = self.build(args, value);
        support::oracle::success(&output, "native Flux crate build");
        assert!(!self.path().join("compiler-was-called").exists());
        String::from_utf8(output.stderr).unwrap()
    }
    fn check(&self, args: &[&str]) -> (bool, String) {
        let executable = Path::new(env!("CARGO_BIN_EXE_flux"));
        let mut command = self.subcommand(executable, "check", args, "");
        let output =
            support::process::run(&mut command, self.path(), "check", Duration::from_secs(120))
                .completed();
        assert!(!self.path().join("compiler-was-called").exists());
        (
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }
    fn run(&self, expected: &[u8]) {
        let output = Command::new(self.path().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "native executable");
        assert_eq!(output.stdout, expected);
    }
}

#[test]
fn compact_debug_rebuilds_native_artifacts_when_the_policy_changes() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "helper/src/lib.rs",
        "pub fn value() -> u32 { if cfg!(debug_assertions) { 42 } else { 0 } }\n",
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{} {}\", cfg!(debug_assertions), helper::value()); }\n",
    );

    for (compact, status) in [
        (false, "Compiling"),
        (true, "Compiling"),
        (true, "Fresh"),
        (false, "Compiling"),
    ] {
        let mut command = f.command(&[], "");
        command
            .env("FLUX_DAEMON", "0")
            .env_remove("FLUX_EXPERIMENT_COMPACT_DEBUG");
        if compact {
            command.env("FLUX_EXPERIMENT_COMPACT_DEBUG", "1");
        }
        let output =
            support::process::run(&mut command, f.path(), "build", Duration::from_secs(120))
                .completed();
        support::oracle::success(&output, "debug build");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(&format!("{status} helper")), "{stderr}");
        assert!(stderr.contains(&format!("{status} app")), "{stderr}");
        f.run(b"true 42\n");
    }
}

#[test]
fn a_recorded_plan_follows_manifests_targets_configuration_and_environment() {
    let f = Fixture::new();
    let manifest = |features: &str| {
        format!(
            "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
             [features]\ndefault=[{features}]\nloud=[]\n"
        )
    };
    f.write("Cargo.toml", &manifest(""));
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    );
    let main = |text: &str| {
        format!(
            "fn main() {{ println!(\"{text} {{}} {{:?}}\", cfg!(feature = \"loud\"), \
             option_env!(\"SETTING\")); }}\n"
        )
    };
    f.write("src/main.rs", &main("first"));
    let build = |value: &str, output: &str| {
        let mut command = f.command(&["--timings"], value);
        let result = support::process::run(
            command.env("FLUX_DAEMON", "0"),
            f.path(),
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&result, "recorded plan build");
        f.run(format!("{output}\n").as_bytes());
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("reused recorded package plan")
    };
    // A plan is recorded only if its inputs had settled when planning began.
    let settle = || std::thread::sleep(Duration::from_millis(2100));

    settle();
    assert!(!build("a", "first false None"));
    assert!(build("a", "first false None"));
    f.write("src/main.rs", &main("second"));
    assert!(build("a", "second false None"));
    assert!(!build("b", "second false None"), "the environment changed");

    f.write("Cargo.toml", &manifest("'loud'"));
    assert!(!build("a", "second true None"), "the manifest changed");
    f.write("Cargo.toml", &manifest(""));
    assert!(build("a", "second false None"), "the contents match again");

    f.write(".cargo/config.toml", "[env]\nSETTING='set'\n");
    assert!(!build("a", "second false Some(\"set\")"));
    f.write("src/bin/tool.rs", "fn main() {}\n");
    assert!(!build("a", "second false Some(\"set\")"));
    assert!(f.path().join("target/flux/debug/tool").is_file());
    settle();
    assert!(!build("a", "second false Some(\"set\")"));
    assert!(build("a", "second false Some(\"set\")"));

    for record in std::fs::read_dir(f.path().join("target/flux/plans")).unwrap() {
        let path = record.unwrap().path();
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(path, bytes).unwrap();
    }
    assert!(
        !build("a", "second false Some(\"set\")"),
        "a damaged record"
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn streamed_native_link_matches_buffered_output_and_preserves_failed_links() {
    let f = Fixture::new();
    f.write("main.rs", "fn main() { println!(\"streamed link\"); }\n");
    let path = f.path().join("target/flux/debug/app");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let build = |stream| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fluxc"));
        command
            .args(["build", "main.rs", "-o"])
            .arg(&path)
            .current_dir(f.path())
            .env_remove("FLUX_EXPERIMENT_STREAM_NATIVE_LINK");
        if stream {
            command.env("FLUX_EXPERIMENT_STREAM_NATIVE_LINK", "1");
        }
        support::process::run(
            &mut command,
            f.path(),
            "native link",
            Duration::from_secs(120),
        )
        .completed()
    };
    support::oracle::success(&build(false), "buffered native link");
    let expected = std::fs::read(&path).unwrap();
    support::oracle::success(&build(true), "streamed native link");
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    f.run(b"streamed link\n");

    f.write(
        "main.rs",
        "unsafe extern \"C\" { fn flux_test_missing_link_symbol(); }\n\
         fn main() { unsafe { flux_test_missing_link_symbol() } }\n",
    );
    let failure = build(true);
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("flux_test_missing_link_symbol"));
    assert_eq!(std::fs::read(&path).unwrap(), expected);
}

#[test]
fn build_scripts_without_directives_track_package_files() {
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
        "build.rs",
        r#"fn main() {
            let base = std::fs::read_to_string("input.txt").unwrap();
            let extra = std::fs::read_to_string("extra.txt").unwrap_or_default();
            println!("cargo::rustc-env=PACKAGE_INPUT={base}{extra}");
        }"#,
    );
    f.write(
        "src/main.rs",
        r#"fn main() { println!("{}", env!("PACKAGE_INPUT")); }"#,
    );
    f.write("input.txt", "first");
    let transcripts = f.path().join("target");
    std::fs::create_dir_all(&transcripts).unwrap();
    let build = || {
        let output = support::process::run(
            &mut f.command(&[], ""),
            &transcripts,
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&output, "native Flux crate build");
        String::from_utf8(output.stderr).unwrap()
    };
    build();
    f.run(b"first\n");
    f.write("target/irrelevant.txt", "generated outside package inputs");
    assert!(build().contains("fresh build script app"));
    f.write("input.txt", "second");
    build();
    f.run(b"second\n");
    f.write("extra.txt", " added");
    build();
    f.run(b"second added\n");
    std::fs::remove_file(f.path().join("extra.txt")).unwrap();
    build();
    f.run(b"second\n");
}

#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn panic_profiles_keep_separate_dependencies_and_preserve_target_cfg() {
    let f = Fixture::new();
    let manifest = "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n";
    f.write(
        "Cargo.toml",
        &format!("{manifest}[profile.dev]\npanic='unwind'\n"),
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    f.write("build.rs", r#"fn main(){println!("cargo:rustc-env=TARGET_PANIC={}",std::env::var("CARGO_CFG_PANIC").unwrap());}"#);
    f.write("helper/src/lib.rs", r#"
pub fn strategy()->bool{cfg!(panic="unwind")}
pub fn fail(){struct Cleanup;impl Drop for Cleanup{fn drop(&mut self){println!("dependency cleanup");}} let _value=Cleanup;panic!("dependency payload");}
"#);
    f.write(
        "src/main.rs",
        r#"
fn main(){
    assert_eq!(helper::strategy(),cfg!(panic="unwind"));
    #[cfg(panic="unwind")] {
        assert_eq!(env!("TARGET_PANIC"),"unwind");
        std::panic::set_hook(Box::new(|_|{}));
        let error=std::panic::catch_unwind(helper::fail).unwrap_err();
        assert_eq!(*error.downcast_ref::<&str>().unwrap(),"dependency payload");
        println!("unwind");
    }
    #[cfg(panic="abort")] {assert_eq!(env!("TARGET_PANIC"),"abort");println!("abort");}
}
"#,
    );
    let first = f.success(&["-j", "2"], "unused");
    assert!(first.contains("Compiling helper"), "{first}");
    f.run(b"dependency cleanup\nunwind\n");
    let fresh = f.success(&["-j", "2"], "unused");
    assert!(
        fresh.contains("Fresh helper") && fresh.contains("Fresh app"),
        "{fresh}"
    );
    f.write(
        "Cargo.toml",
        &format!("{manifest}[profile.dev]\npanic='abort'\n"),
    );
    let abort = f.success(&["-j", "2"], "unused");
    assert!(abort.contains("Compiling helper"), "{abort}");
    f.run(b"abort\n");
    f.write(
        "Cargo.toml",
        &format!("{manifest}[profile.dev]\npanic='unwind'\n"),
    );
    // Each strategy keeps its own dependency artifacts, so switching back
    // reuses the unwinding build.
    let unwind = f.success(&["-j", "2"], "unused");
    assert!(unwind.contains("Fresh helper"), "{unwind}");
    f.run(b"dependency cleanup\nunwind\n");
}

/// `fixtures/unwind_order/expected.txt` is what rustc prints for the program
/// with `panic = "unwind"`, in debug and release builds alike.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn unwinding_builds_run_destructors_in_rustc_order_at_each_optimization_level() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n\
         [profile.dev]\npanic='unwind'\n[profile.release]\npanic='unwind'\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "helper/src/lib.rs",
        include_str!("fixtures/unwind_order/helper.rs.txt"),
    );
    f.write(
        "src/main.rs",
        include_str!("fixtures/unwind_order/main.rs.txt"),
    );
    for (args, profile) in [(&[][..], "debug"), (&["--release"][..], "release")] {
        f.success(args, "");
        let output = Command::new(f.path().join("target/flux").join(profile).join("app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "native executable");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            include_str!("fixtures/unwind_order/expected.txt"),
            "{profile}"
        );
    }
}

#[test]
fn used_initializers_run_across_edition_and_crate_boundaries() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2021'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    f.write(
        "helper/src/lib.rs",
        r#"
use std::sync::atomic::{AtomicU32, Ordering};

#[macro_export]
macro_rules! register {
    ($callback:path) => {
        const _: () = {
            #[used]
            #[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func,mod_init_funcs")]
            #[cfg_attr(target_os = "linux", link_section = ".init_array")]
            static REGISTRATION: unsafe extern "C" fn() = $callback;
        };
    };
}

static CALLS: AtomicU32 = AtomicU32::new(0);
pub fn increment() { CALLS.fetch_add(1, Ordering::Relaxed); }
pub fn calls() -> u32 { CALLS.load(Ordering::Relaxed) }
unsafe extern "C" fn register_library() { increment(); }
register!(register_library);
"#,
    );
    f.write(
        "src/main.rs",
        r#"
unsafe extern "C" fn register_application() { helper::increment(); }
helper::register!(register_application);
fn main() { println!("{}", helper::calls()); }
"#,
    );
    f.success(&[], "unused");
    f.run(b"2\n");
    assert!(f.success(&[], "unused").contains("Fresh helper"));
    f.run(b"2\n");
}

#[test]
fn concurrent_crates_share_builtins_and_keep_type_identities_separate() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','left','right']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleft={path='../left'}\nright={path='../right'}\n");
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['left','right']\n[[package]]\nname='left'\nversion='0.1.0'\n[[package]]\nname='right'\nversion='0.1.0'\n");
    for (name, ty, value) in [("left", "u32", 11), ("right", "u64", 13)] {
        f.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n"),
        );
        f.write(&format!("{name}/src/lib.rs"), &format!("pub struct Item(pub {ty}); pub fn identity()->core::any::TypeId{{core::any::TypeId::of::<Item>()}} pub fn value()->{ty}{{{value}}}"));
    }
    f.write("app/src/main.rs", "fn main(){assert_ne!(left::identity(),right::identity());println!(\"{} {} {}\",cfg!(debug_assertions),left::value(),right::value());}");
    let mut command = f.command(&["-j", "4"], "unused");
    command.env("FLUX_BUILTINS_TRACE", "1");
    let output = support::process::run(
        &mut command,
        f.path(),
        "shared-builtins",
        Duration::from_secs(120),
    )
    .completed();
    support::oracle::success(&output, "shared builtins build");
    let trace = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        trace.matches("flux builtins: suite ").count()
            + trace.matches("flux builtins: source (").count(),
        1,
        "{trace}"
    );
    f.run(b"true 11 13\n");

    let first = f.success(&["-j", "4", "--fast-build"], "unused");
    assert!(first.contains("Compiling app"), "{first}");
    let fresh = f.success(&["-j", "4", "--fast-build"], "unused");
    assert!(fresh.contains("Fresh app"), "{fresh}");
    let fast = Command::new(f.path().join("target/flux/fast/app"))
        .output()
        .unwrap();
    support::oracle::success(&fast, "fast build executable");
    assert_eq!(fast.stdout, b"false 11 13\n");
    let conflict = f.build(&["-O", "--fast-build"], "unused");
    assert!(!conflict.status.success());
}

#[test]
fn diamond_build_reuses_inputs_and_recovers_from_failures() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[workspace]\nmembers=['app','left','right','shared']\ndefault-members=['app']\nresolver='3'\n");
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleft={path='../left'}\nright={path='../right'}\n");
    f.write("left/Cargo.toml", "[package]\nname='left'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nshared={path='../shared'}\n");
    f.write("right/Cargo.toml", "[package]\nname='right'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nrenamed={package='shared',path='../shared'}\n");
    f.write(
        "shared/Cargo.toml",
        "[package]\nname='shared'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("shared/src/lib.rs", "pub fn value()->u32 { 10 }\n");
    f.write(
        "left/src/lib.rs",
        "pub fn value()->u32 { shared::value()+1 }\n",
    );
    f.write("right/build.rs", "fn main(){let out=std::env::var(\"OUT_DIR\").unwrap();std::fs::write(format!(\"{out}/generated.rs\"),\"pub fn extra()->u32{2}\").unwrap();}\n");
    f.write("right/src/lib.rs", "include!(concat!(env!(\"OUT_DIR\"),\"/generated.rs\"));pub fn value()->u32 { renamed::value()+extra() }\n");
    f.write("app/build.rs", "fn main(){println!(\"cargo::rustc-env=BUILD_VALUE={}\",std::env::var(\"BUILD_VALUE\").unwrap());}\n");
    f.write(
        "app/src/main.rs",
        "fn main(){println!(\"{} {}\",left::value()+right::value(),env!(\"BUILD_VALUE\"));}\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['left','right']\n[[package]]\nname='left'\nversion='0.1.0'\ndependencies=['shared']\n[[package]]\nname='right'\nversion='0.1.0'\ndependencies=['shared']\n[[package]]\nname='shared'\nversion='0.1.0'\n");
    let first = f.success(&["-j", "2"], "first");
    for name in ["shared", "left", "right", "app"] {
        assert!(first.contains(&format!("Compiling {name}")), "{first}");
    }
    f.run(b"23 first\n");
    let second = f.success(&["-j", "1"], "first");
    for name in ["shared", "left", "right", "app"] {
        assert!(second.contains(&format!("Fresh {name}")), "{second}");
    }
    f.run(b"23 first\n");
    // Rewriting identical contents must not rebuild, even though metadata changes.
    f.write("shared/src/lib.rs", "pub fn value()->u32 { 10 }\n");
    let touched = f.success(&["-j", "2"], "first");
    assert!(touched.contains("Fresh shared"), "{touched}");
    assert!(touched.contains("Fresh app"), "{touched}");
    let changed_env = f.success(&[], "second");
    assert!(changed_env.contains("Fresh shared"), "{changed_env}");
    assert!(changed_env.contains("Compiling app"), "{changed_env}");
    f.run(b"23 second\n");
    // A corrupted record or executable cannot authorize reuse.
    f.write("target/flux/debug/app.fresh.json", "incomplete record");
    assert!(f.success(&[], "second").contains("Compiling app"));
    // Its own objects are checked separately, so it links again from them.
    f.write("target/flux/debug/app", "corrupt executable");
    assert!(f.success(&[], "second").contains("Relinked app"));
    f.run(b"23 second\n");
    // A body edit keeps `shared`'s interface, so its dependents stay and the
    // executable only links again.
    f.write("shared/src/lib.rs", "pub fn value()->u32 { 20 }\n");
    let changed = f.success(&[], "second");
    assert!(changed.contains("Compiling shared"), "{changed}");
    assert!(changed.contains("Relinked app"), "{changed}");
    for name in ["left", "right"] {
        assert!(changed.contains(&format!("Fresh {name}")), "{changed}");
    }
    f.run(b"43 second\n");
    // An interface edit rebuilds them.
    f.write(
        "shared/src/lib.rs",
        "pub fn value()->u32 { 20 }\npub fn unused()->u32 { 0 }\n",
    );
    let changed = f.success(&[], "second");
    for name in ["shared", "left", "right", "app"] {
        assert!(changed.contains(&format!("Compiling {name}")), "{changed}");
    }
    f.run(b"43 second\n");
    f.write("shared/src/lib.rs", "pub fn value()->u32 { missing }\n");
    let failed = f.build(&[], "second");
    assert!(!failed.status.success());
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("Compiling app"));
    f.write("shared/src/lib.rs", "pub fn value()->u32 { 30 }\n");
    f.success(&[], "second");
    f.run(b"63 second\n");
    f.success(&["-O"], "second");
    f.run(b"63 second\n");
    assert!(f.success(&["-O"], "second").contains("Fresh app"));
    assert!(f.success(&[], "second").contains("Fresh app"));
    let shared = std::fs::read_dir(f.path().join("target/flux/debug/deps"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("shared-")
                && path
                    .extension()
                    .is_some_and(|extension| extension == "flib")
        })
        .unwrap();
    // A settled archive can be reused through its small freshness record.
    std::thread::sleep(Duration::from_secs(2));
    assert!(f.success(&[], "second").contains("Fresh shared"));
    let record = shared.with_extension("flib.fresh");
    let verified = std::fs::read(&record).unwrap();
    std::fs::write(&record, b"incomplete record").unwrap();
    assert!(f.success(&[], "second").contains("Fresh shared"));
    assert_eq!(std::fs::read(&record).unwrap(), verified);
    // Changing the archive's content while preserving its size and mtime
    // must invalidate the record and allow the regular corruption recovery.
    let modified = std::fs::metadata(&shared).unwrap().modified().unwrap();
    let mut corrupt = std::fs::read(&shared).unwrap();
    corrupt[68] ^= 1;
    std::fs::write(&shared, corrupt).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&shared)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert!(f.success(&[], "second").contains("Compiling shared"));
    f.run(b"63 second\n");
    std::fs::remove_file(shared).unwrap();
    let restored = f.success(&[], "second");
    assert!(restored.contains("Compiling shared"), "{restored}");
    assert!(restored.contains("Fresh left"), "{restored}");
    f.run(b"63 second\n");
    let library = if cfg!(target_os = "macos") {
        "System"
    } else {
        "c"
    };
    f.write("app/src/main.rs", &format!(
        "#[link(name={library:?})] unsafe extern \"C\" {{}} fn main(){{println!(\"native link\");}}\n"
    ));
    f.success(&[], "second");
    assert!(f.success(&[], "second").contains("Fresh app"));
    f.run(b"native link\n");
    let invalid = f.build(&["-j", "0"], "second");
    assert!(!invalid.status.success());
}

#[test]
fn default_flux_macro_host_with_dependency_rebuilds_consumers() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmacros={path='macros'}\n");
    f.write("macros/Cargo.toml", "[package]\nname='macros'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n[dependencies]\nhelper={path='../helper'}\n");
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("helper/src/lib.rs", "pub fn value()->u32{42}\n");
    f.write("macros/src/lib.rs", "extern crate proc_macro;use proc_macro::TokenStream;#[proc_macro] pub fn answer(_:TokenStream)->TokenStream{helper::value().to_string().parse().unwrap()}\n");
    f.write(
        "src/main.rs",
        "fn main(){println!(\"{}\",macros::answer!());}\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['macros']\n[[package]]\nname='macros'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    f.success(&["-j", "2"], "first");
    f.run(b"42\n");
    // As with Cargo, an unchanged consumer of a macro is fresh.
    let second = f.success(&["-j", "2"], "first");
    assert!(second.contains("Fresh app"), "{second}");
    f.write("helper/src/lib.rs", "pub fn value()->u32{73}\n");
    f.success(&[], "first");
    f.run(b"73\n");
}

#[test]
fn builds_use_cargo_configuration_and_the_caller_environment() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    );
    f.write(
        ".cargo/config.toml",
        "[env]\nCONFIGURED='yes'\n[build]\nrustflags=['--cfg','flagged']\n",
    );
    f.write(
        "build.rs",
        "fn main() {\n\
         println!(\"  cargo::rustc-cfg=indented\");\n\
         for name in [\"CARGO\", \"RUSTDOC\"] { std::env::var_os(name).unwrap(); }\n\
         }\n",
    );
    f.write(
        "src/main.rs",
        "fn main() {\n\
         println!(\"{} {}\", env!(\"CONFIGURED\"), env!(\"BUILD_VALUE\"));\n\
         println!(\"{} {}\", cfg!(flagged), cfg!(indented));\n\
         println!(\"{:?}\", option_env!(\"CARGO_PKG_UNKNOWN\"));\n\
         }\n",
    );
    f.success(&[], "one");
    f.run(b"yes one\ntrue true\nNone\n");
    assert!(f.success(&[], "one").contains("Fresh app"));
    // The source reads this variable, so a new value rebuilds it.
    assert!(f.success(&[], "two").contains("Compiling app"));
    f.run(b"yes two\ntrue true\nNone\n");

    f.write(
        ".cargo/config.toml",
        "[build]\nrustflags=['-Cdebuginfo=1','-Zunknown']\n",
    );
    let rejected = f.build(&[], "two");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("-Zunknown"));
}

#[test]
fn fresh_crates_repeat_warnings_and_killed_builds_leave_no_stages() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n",
    );
    let library = "#![warn(arithmetic_overflow)]\npub fn f() -> u8 { let x: u8 = 255; x + 1 }\n";
    f.write("src/lib.rs", library);
    f.write("src/main.rs", "fn main() { let _ = app::f; }\n");
    let warnings = |log: String| log.matches("warning: this arithmetic operation").count();
    assert_eq!(warnings(f.success(&[], "")), 1);
    let stage = f.path().join("target/flux/debug/deps/.flux-pipeline-1-2");
    std::fs::create_dir_all(&stage).unwrap();
    f.write("src/main.rs", "fn main() { let _ = app::f(); }\n");
    assert_eq!(warnings(f.success(&[], "")), 1);
    assert!(!stage.exists());
    f.write("src/lib.rs", &library.replace("x + 1", "x"));
    assert_eq!(warnings(f.success(&[], "")), 0);
    assert_eq!(warnings(f.success(&[], "")), 0);
}

#[test]
fn workspace_defaults_build_libraries_and_all_enabled_binaries_in_separate_profiles() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[workspace]\nmembers=['app','helper','excluded']\ndefault-members=['app','helper']\nresolver='3'\n[workspace.package]\ndescription='workspace description'\n");
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\ndescription.workspace=true\ndefault-run='primary'\n[[bin]]\nname='primary'\npath='src/main.rs'\n[features]\nextra=[]\n[[bin]]\nname='gated'\npath='gated.rs'\nrequired-features=['extra']\n");
    f.write("app/src/lib.rs", "pub fn value()->u32{42}\n");
    f.write("app/build.rs", "fn main(){assert_eq!(env!(\"CARGO_PKG_DESCRIPTION\"),\"workspace description\");println!(\"cargo::rustc-env=TARGET_PROFILE={}:{}:{}\",std::env::var(\"PROFILE\").unwrap(),std::env::var(\"OPT_LEVEL\").unwrap(),std::env::var(\"DEBUG\").unwrap());}\n");
    f.write("app/src/main.rs", "fn main(){assert_eq!(env!(\"CARGO_PKG_DESCRIPTION\"),\"workspace description\");println!(\"{} {} {}\",app::value(),cfg!(debug_assertions),env!(\"TARGET_PROFILE\"));}\n");
    f.write(
        "app/src/bin/second.rs",
        "fn main(){println!(\"second\");}\n",
    );
    f.write(
        "app/gated.rs",
        "compile_error!(\"disabled binary should be skipped\");\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("helper/src/lib.rs", "pub fn helper()->u32{7}\n");
    f.write(
        "excluded/Cargo.toml",
        "[package]\nname='excluded'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "excluded/src/main.rs",
        "compile_error!(\"excluded member\");\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n[[package]]\nname='helper'\nversion='0.1.0'\n[[package]]\nname='excluded'\nversion='0.1.0'\n");
    let built = f.success(&[], "");
    assert_eq!(built.matches("Compiling app\n").count(), 1, "{built}");
    for file in ["primary", "second", "libapp.flib", "libhelper.flib"] {
        assert!(
            f.path().join("target/flux/debug").join(file).is_file(),
            "{file}"
        );
    }
    assert!(!f.path().join("target/flux/debug/excluded").exists());
    let run = |profile: &str| {
        let result = Command::new(f.path().join("target/flux").join(profile).join("primary"))
            .output()
            .unwrap();
        support::oracle::success(&result, "workspace binary");
        result.stdout
    };
    assert_eq!(run("debug"), b"42 true debug:0:true\n");
    f.success(&["--release"], "");
    let release = Command::new(f.path().join("target/flux/release/primary"))
        .output()
        .unwrap();
    support::oracle::success(&release, "release binary");
    assert_eq!(release.stdout, b"42 false release:3:false\n");
    assert_eq!(run("debug"), b"42 true debug:0:true\n");
    assert!(!f.build(&["--workspace"], "").status.success());
    let explicit = f.success(&["-p", "helper", "--lib"], "");
    assert!(!explicit.contains("Compiling app"));
}

#[test]
fn parallel_library_build_preserves_the_last_graph_on_backend_failure() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[workspace]\nmembers=['middle','leaf']\n[dependencies]\nmiddle={path='middle'}\n",
    );
    f.write(
        "middle/Cargo.toml",
        "[package]\nname='middle'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n",
    );
    f.write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['middle']\n[[package]]\nname='leaf'\nversion='0.1.0'\n[[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['leaf']\n",
    );
    f.write("src/lib.rs", "pub fn answer() -> u32 { middle::answer() }");
    f.write(
        "middle/src/lib.rs",
        "pub fn answer() -> u32 { leaf::identity(leaf::value()) }",
    );
    let leaf = "#[inline(never)] pub fn value() -> u32 { 42 }\npub fn identity<T>(value: T) -> T { value }";
    f.write("leaf/src/lib.rs", leaf);
    let args = ["--lib", "--timings", "-j4"];
    let build = || {
        let mut command = f.command(&args, "");
        command.env("FLUX_EXPERIMENT_PIPELINE_ENCODING", "1");
        support::process::run(&mut command, f.path(), "build", Duration::from_secs(120)).completed()
    };
    let success = || {
        let output = build();
        support::oracle::success(&output, "native Flux crate build");
        assert!(!f.path().join("compiler-was-called").exists());
        String::from_utf8(output.stderr).unwrap()
    };
    let first = success();
    assert!(first.contains("Metadata ready leaf"), "{first}");
    let warm = success();
    for name in ["leaf", "middle", "app"] {
        assert!(warm.contains(&format!("Fresh {name}")), "{warm}");
    }

    let profile = f.path().join("target/flux/debug");
    let deps = profile.join("deps");
    let archive = profile.join("libapp.flib");
    let saved = || {
        std::fs::read_dir(&deps)
            .unwrap()
            .filter_map(|entry| {
                let path = entry.unwrap().path();
                path.extension().is_some_and(|ext| ext == "flib").then(|| {
                    let bytes = std::fs::read(&path).unwrap();
                    (path, bytes)
                })
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let old_graph = saved();
    let old_output = std::fs::read(&archive).unwrap();
    f.write(
        "leaf/src/lib.rs",
        &format!(
            "{leaf}\npub fn native_error() {{ unsafe {{ core::arch::asm!(\"flux_invalid_instruction\") }} }}"
        ),
    );
    let failed = build();
    assert!(!failed.status.success());
    let message = String::from_utf8(failed.stderr).unwrap();
    assert!(message.contains("Metadata ready leaf"), "{message}");
    assert!(message.contains("flux_invalid_instruction"), "{message}");
    assert_eq!(saved(), old_graph);
    assert_eq!(std::fs::read(&archive).unwrap(), old_output);
    assert!(std::fs::read_dir(&deps).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".flux-pipeline-")
    }));

    f.write("leaf/src/lib.rs", &leaf.replace("42", "43"));
    success();
    f.write("main.rs", "fn main() { println!(\"{}\", app::answer()); }");
    let app = saved()
        .into_keys()
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("app-")
        })
        .unwrap();
    let bin = f.path().join("use-library");
    let output = Command::new(env!("CARGO_BIN_EXE_fluxc"))
        .current_dir(f.path())
        .args(["build", "main.rs", "--extern"])
        .arg(format!("app={}", app.display()))
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    support::oracle::success(&output, "link the rebuilt archive graph");
    let output = Command::new(bin).output().unwrap();
    support::oracle::success(&output, "run the rebuilt archive graph");
    assert_eq!(output.stdout, b"43\n");
}

#[test]
fn early_target_libraries_are_published_only_after_host_success() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nexclude=['leaf']\n[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='leaf'}\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['leaf']\n[[package]]\nname='leaf'\nversion='0.1.0'\n",
    );
    f.write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("leaf/src/lib.rs", "pub fn answer() -> u32 { 42 }");
    f.write("src/lib.rs", "pub fn answer() -> u32 { leaf::answer() }");
    f.write(
        "build.rs",
        r#"fn main() {
    println!("cargo:rerun-if-env-changed=BUILD_VALUE");
    assert!(std::env::var("BUILD_VALUE").unwrap() != "fail", "host failure");
}"#,
    );
    let args = ["--lib", "--macro-host-compiler", "rustc", "-j4"];
    let failed = f.build(&args, "fail");
    assert!(!failed.status.success());
    let stderr = String::from_utf8(failed.stderr).unwrap();
    assert!(stderr.contains("Compiling leaf"), "{stderr}");
    assert!(stderr.contains("host failure"), "{stderr}");
    let output = f.path().join("target/flux/debug");
    assert!(!output.join("libapp.flib").exists());
    assert!(
        std::fs::read_dir(output.join("deps"))
            .unwrap()
            .next()
            .is_none()
    );

    let clean = f.success(&args, "ok");
    assert_eq!(clean.matches("Compiling leaf").count(), 1, "{clean}");
    assert!(output.join("libapp.flib").is_file());
    let warm = f.success(&args, "ok");
    assert!(warm.contains("Fresh leaf"), "{warm}");
    assert!(warm.contains("Fresh app"), "{warm}");
}

#[test]
fn arena_library_export_dispatch_terminates() {
    let f = Fixture::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../flux-arena/src/lib.rs");
    let mut command = Command::new(env!("CARGO_BIN_EXE_fluxc"));
    command
        .args(["build", "--crate-type", "lib"])
        .arg(source)
        .arg("-o")
        .arg(f.path().join("arena.flib"));
    let output = support::process::run(
        &mut command,
        f.path(),
        "arena-library",
        Duration::from_secs(60),
    )
    .completed();
    support::oracle::success(&output, "generic library export dispatch");
    assert!(f.path().join("arena.flib").is_file());
}

#[test]
fn dependency_global_asm_survives_whole_program_lowering() {
    // A build script's link request makes the executable one program, which
    // lowers the fresh dependency again from its metadata.
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    f.write(
        "helper/build.rs",
        "fn main() { println!(\"cargo:rustc-link-lib=m\"); }\n",
    );
    f.write(
        "helper/src/lib.rs",
        r#"
#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(".globl _helper_seven", ".p2align 2", "_helper_seven:", "mov x0, #7", "ret");
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(".globl helper_seven", "helper_seven:", "mov eax, 7", "ret");
unsafe extern "C" { fn helper_seven() -> u32; }
pub fn seven() -> u32 { unsafe { helper_seven() } }
"#,
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", helper::seven()); }\n",
    );
    f.success(&[], "unused");
    f.run(b"7\n");
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", helper::seven() + 1); }\n",
    );
    assert!(f.success(&[], "unused").contains("Fresh helper"));
    f.run(b"8\n");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_asm_survives_library_artifact_reuse() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper']\ndefault-members=['app']\nresolver='3'\n",
    );
    f.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='../helper'}\n");
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    f.write("helper/src/lib.rs", r#"
use core::arch::{asm, x86_64::__m128i};
pub fn byte(input:u8)->u8 {
    let output:u8;
    // SAFETY: only the declared byte register is modified.
    unsafe { asm!("xor {0}, 0xff", inout(reg_byte) input => output, options(pure,nomem,nostack)); }
    output
}
pub fn mask(a:__m128i,b:__m128i)->u32 {
    let equal:__m128i;
    let mask:u32;
    // SAFETY: SSE2 is baseline; the instructions use only declared registers.
    unsafe {
        asm!("pcmpeqb {a}, {b}", a=inlateout(xmm_reg)a=>equal, b=in(xmm_reg)b, options(pure,nomem,nostack,preserves_flags));
        asm!("pmovmskb {mask:e}, {a}", mask=lateout(reg)mask, a=in(xmm_reg)equal, options(pure,nomem,nostack,preserves_flags));
    }
    mask
}
"#);
    let source = "fn main(){let a=unsafe{core::arch::x86_64::_mm_set1_epi8(1)};println!(\"{} {}\",helper::byte(0xa5),helper::mask(a,a));}";
    f.write("app/src/main.rs", source);
    assert!(f.success(&[], "unused").contains("Compiling helper"));
    f.run(b"90 65535\n");
    f.write(
        "app/src/main.rs",
        &format!("{source}\n// rebuild only the consumer\n"),
    );
    let rebuilt = f.success(&[], "unused");
    assert!(rebuilt.contains("Fresh helper"), "{rebuilt}");
    assert!(rebuilt.contains("Compiling app"), "{rebuilt}");
    f.run(b"90 65535\n");
}

#[test]
fn native_cutoff_reuses_dependency_objects_and_tracks_edits() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nhelper={path='helper'}\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", helper::value()); }\n",
    );
    f.write("helper/src/lib.rs", "pub fn value() -> u32 { 42 }\n");

    let build = |mode: Option<&str>| {
        let mut command = f.command(&["--timings"], "unused");
        if let Some(mode) = mode {
            command.env("FLUX_EXPERIMENTAL_NATIVE_LINK", mode);
        } else {
            command.env_remove("FLUX_EXPERIMENTAL_NATIVE_LINK");
        }
        let label = mode.unwrap_or("default");
        let output = support::process::run(&mut command, f.path(), label, Duration::from_secs(120))
            .completed();
        support::oracle::success(&output, label);
        assert!(!f.path().join("compiler-was-called").exists());
        String::from_utf8(output.stderr).unwrap()
    };

    let control = build(Some("separate"));
    assert!(!control.contains("native cutoff:"), "{control}");
    f.run(b"42\n");
    let switched = build(None);
    assert!(switched.contains("Compiling app"), "{switched}");
    assert!(switched.contains("Fresh helper"), "{switched}");
    assert!(
        switched.lines().any(|line| {
            line.strip_prefix("native cutoff: ")
                .and_then(|rest| rest.strip_suffix(" verified dependency instances"))
                .and_then(|count| count.parse::<usize>().ok())
                .is_some_and(|count| count > 0)
        }),
        "{switched}"
    );
    f.run(b"42\n");

    let unchanged = build(None);
    assert!(unchanged.contains("Fresh app"), "{unchanged}");

    f.write("helper/src/lib.rs", "pub fn value() -> u32 { 73 }\n");
    let edited = build(None);
    assert!(edited.contains("Compiling helper"), "{edited}");
    f.run(b"73\n");
}

/// The compiler beside a built-in suite of its own.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn staged_compiler(strategy: &str) -> (scratch::Scratch, std::path::PathBuf) {
    let staged = scratch::Scratch::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/native-build-staging"),
    );
    let wrapper = staged.path().join("flux");
    let compiler = staged.path().join("fluxc");
    std::fs::copy(env!("CARGO_BIN_EXE_flux"), &wrapper).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_fluxc"), &compiler).unwrap();
    let stage = Command::new(&compiler)
        .args(["build-builtins", "-C", &format!("panic={strategy}")])
        .env_remove("FLUX_BUILTINS_SOURCE")
        .output()
        .unwrap();
    support::oracle::success(&stage, "stage built-ins for the native fixture");
    (staged, wrapper)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn native_executable_reuses_current_dependency_specializations(strategy: &str) {
    let f = Fixture::new();
    let (_staged, wrapper) = staged_compiler(strategy);
    f.write(
        "Cargo.toml",
        &format!(
            "[workspace]\nmembers=['helper']\ndefault-members=['.']\n\
             [package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
             [dependencies]\nhelper={{path='helper'}}\n[profile.release]\npanic='{strategy}'\n\
             [profile.dev]\npanic='{strategy}'\n"
        ),
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    let helper = |offset: u32| {
        let fixture = include_str!("../../../tests/run/specialized_closure_sum.rs");
        f.write(
            "helper/src/lib.rs",
            &format!(
                "{fixture}\n\
                 #[track_caller] pub fn location() -> &'static str {{\n\
                     std::panic::Location::caller().file()\n\
                 }}\n\
                 pub fn value() -> u32 {{\n\
                     specialized_closure_sum({offset})\n\
                 }}\n"
            ),
        );
    };
    let consumer = |file: &str, word: &str| {
        f.write(
            file,
            &format!(
                r#"fn main() {{
                    let items = vec![String::from("{word}")];
                    println!("{{}} {{}} {{}}", helper::value(),
                        helper::location().ends_with(file!()), items[0]);
                }}"#
            ),
        );
    };
    let run_with_policy = |args: &[&str], compact_debug: bool| {
        let mut command = f.command_from(&wrapper, args, "");
        command
            .env_remove("FLUX_BUILTINS_SOURCE")
            .env_remove("FLUX_EXPERIMENTAL_NATIVE_LINK")
            .env_remove("FLUX_EXPERIMENT_COMPACT_DEBUG")
            .env_remove("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS")
            .env("FLUX_DAEMON", "0");
        if compact_debug {
            command.env("FLUX_EXPERIMENT_COMPACT_DEBUG", "1");
        }
        if args.contains(&"--release") {
            // Without this, a release program has no dependency objects.
            command.env("FLUX_EXPERIMENTAL_NATIVE_LINK", "cutoff");
        } else {
            command.env("FLUX_BACKEND_UNITS", "4");
        }
        let built =
            support::process::run(&mut command, f.path(), "build", Duration::from_secs(120))
                .completed();
        support::oracle::success(&built, "native fixture build");
        assert!(!f.path().join("compiler-was-called").exists());
        String::from_utf8(built.stderr).unwrap()
    };
    let run_build = |args: &[&str]| run_with_policy(args, false);
    let release = f.path().join("target/flux/release");
    let build = |target: &str, expected: &str| {
        let log = run_build(&["--release", "--timings", "--bin", target]);
        let output = Command::new(release.join(target)).output().unwrap();
        support::oracle::success(&output, "specialized executable");
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(
            !release
                .join(format!("{target}.dependency-specializations"))
                .exists()
        );
        log
    };

    helper(3);
    consumer("src/main.rs", "first");
    consumer("src/bin/second.rs", "another");
    let library = run_build(&["--release", "--timings", "--lib", "-p", "helper"]);
    assert!(
        library.contains("Preparing native specializations"),
        "{library}"
    );
    let mut entries: Vec<_> = std::fs::read_dir(release.join("deps"))
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("helper-")
                        && name.ends_with(".flib.dependency-specializations")
                })
                .then_some(path)
        })
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let cache = entries.pop().unwrap();
    let original = std::fs::read(&cache).unwrap();

    let first = build("app", "25 true first\n");
    assert!(first.contains("Fresh helper"), "{first}");
    assert!(
        !first.contains("dependency specialization lowering"),
        "{first}"
    );
    let another = build("second", "25 true another\n");
    assert!(
        !another.contains("dependency specialization lowering"),
        "{another}"
    );

    // An old executable-owned entry must not take precedence over the
    // library companion, including when the companion needs rebuilding.
    std::fs::write(
        release.join("app.demand.dependency-specializations"),
        b"stale executable cache",
    )
    .unwrap();
    consumer("src/main.rs", "edited");
    let edited = build("app", "25 true edited\n");
    assert!(!edited.contains("Compiling helper"), "{edited}");
    assert!(
        !edited.contains("dependency specialization lowering"),
        "{edited}"
    );
    assert_eq!(std::fs::read(&cache).unwrap(), original);

    let mut corrupt = original.clone();
    *corrupt.last_mut().expect("cache contains an object") ^= 1;
    std::fs::write(&cache, corrupt).unwrap();
    consumer("src/main.rs", "again");
    let recovered = build("app", "25 true again\n");
    assert!(
        recovered.contains("dependency specialization cache write"),
        "{recovered}"
    );
    assert_eq!(std::fs::read(&cache).unwrap(), original);

    helper(5);
    let changed = build("app", "27 true again\n");
    let prepared = changed
        .find("Preparing native specializations")
        .expect(&changed);
    let launcher = changed.find("Compiling app").expect(&changed);
    assert!(prepared < launcher, "{changed}");
    assert_ne!(std::fs::read(&cache).unwrap()[..32], original[..32]);

    let debug = f
        .path()
        .join("target/flux/debug/app.dependency-specializations");
    let build_debug = |word: &str, value: u32, compact: bool| {
        consumer("src/main.rs", word);
        let log = run_with_policy(&["--timings", "--bin", "app"], compact);
        f.run(format!("{value} true {word}\n").as_bytes());
        log
    };
    let first = build_debug("debug", 27, false);
    assert!(
        first.contains("dependency specialization cache write"),
        "{first}"
    );
    let debug_object = std::fs::read(&debug).unwrap();
    let units = debug.with_extension("specializations.backend-units");
    assert!(units.join("unit-0.json").is_file());
    assert!(!units.join("unit-0.o").exists());
    let edited = build_debug("debug edit", 27, false);
    assert!(
        edited.contains("reused compiled dependency specializations"),
        "{edited}"
    );
    assert_eq!(std::fs::read(&debug).unwrap(), debug_object);

    let compact = build_debug("compact", 27, true);
    assert!(
        compact.contains("dependency specialization cache write"),
        "{compact}"
    );
    let compact_object = std::fs::read(&debug).unwrap();
    assert_ne!(compact_object[..32], debug_object[..32]);
    // A private body is in the dependency's own object. The kept object
    // holds only what the published interface identifies.
    helper(7);
    let changed = build_debug("private edit", 29, true);
    assert!(
        changed.contains("reused compiled dependency specializations"),
        "{changed}"
    );
    assert_eq!(std::fs::read(&debug).unwrap(), compact_object);
    let source = std::fs::read_to_string(f.path().join("helper/src/lib.rs")).unwrap();
    let closure = source.replace("|value| value * 2", "|value| value * 3");
    assert_ne!(source, closure);
    f.write("helper/src/lib.rs", &closure);
    let changed = build_debug("closure edit", 40, true);
    assert!(
        changed.contains("dependency specialization cache write"),
        "{changed}"
    );
    assert_ne!(std::fs::read(&debug).unwrap()[..32], compact_object[..32]);
}

/// A release program is compiled from the MIR of its libraries, so nothing
/// links their objects. What a library exports under a fixed name, and what
/// the loader runs, must reach the program without a path that names it.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_program_has_what_its_dependency_exports_in_either_profile() {
    let f = Fixture::new();
    let manifest = |name: &str, rest: &str| {
        format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n{rest}")
    };
    f.write(
        "Cargo.toml",
        &manifest("app", "[dependencies]\nhelper={path='helper'}\n"),
    );
    f.write("helper/Cargo.toml", &manifest("helper", ""));
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "helper/src/lib.rs",
        r#"
use std::sync::atomic::{AtomicU32, Ordering};
pub static STARTED: AtomicU32 = AtomicU32::new(0);
extern "C" fn start() { STARTED.store(41, Ordering::Relaxed); }
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static START: extern "C" fn() = start;
#[unsafe(no_mangle)]
pub extern "C" fn helper_value(value: u32) -> u32 { twice(value) + 1 }
fn twice(value: u32) -> u32 { value * 2 }
#[unsafe(no_mangle)]
pub static HELPER_TABLE: [u32; 3] = [3, 5, 8];
"#,
    );
    f.write(
        "src/main.rs",
        r#"
use std::sync::atomic::Ordering;
unsafe extern "C" {
    fn helper_value(value: u32) -> u32;
    static HELPER_TABLE: [u32; 3];
}
fn main() {
    // SAFETY: the declarations match the definitions in `helper`.
    let (value, table) = unsafe { (helper_value(20), HELPER_TABLE) };
    println!("{} {value} {table:?}", helper::STARTED.load(Ordering::Relaxed));
}
"#,
    );
    for (args, directory) in [(&[][..], "debug"), (&["--release"][..], "release")] {
        f.success(args, "");
        let program = f.path().join("target/flux").join(directory).join("app");
        let output = Command::new(program).output().unwrap();
        support::oracle::success(&output, directory);
        assert_eq!(output.stdout, b"41 41 [3, 5, 8]\n", "{directory}");
    }
}

/// Release programs read the MIR of a library and its other consumers may
/// need its object. Neither build may undo the other.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_release_program_stays_fresh_when_its_library_is_built_too() {
    let f = Fixture::new();
    f.write(
        "Cargo.toml",
        "[workspace]\nmembers=['helper']\ndefault-members=['.']\n\
         [package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
         [dependencies]\nhelper={path='helper'}\n",
    );
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write(
        "Cargo.lock",
        "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
         [[package]]\nname='helper'\nversion='0.1.0'\n",
    );
    f.write(
        "src/main.rs",
        "fn main() { println!(\"{}\", helper::value()); }\n",
    );
    f.write("helper/src/lib.rs", "pub fn value() -> u32 { 42 }\n");
    let app = || f.success(&["--release"], "");
    let run = |expected: &[u8]| {
        let output = Command::new(f.path().join("target/flux/release/app"))
            .output()
            .unwrap();
        support::oracle::success(&output, "release program");
        assert_eq!(output.stdout, expected);
    };
    let first = app();
    assert!(first.contains("Compiling helper"), "{first}");
    run(b"42\n");
    assert!(!app().contains("Compiling"));

    let library = f.success(&["--release", "--lib", "-p", "helper"], "");
    assert!(library.contains("Compiling helper"), "{library}");
    let again = app();
    assert!(!again.contains("Compiling"), "{again}");
    let library = f.success(&["--release", "--lib", "-p", "helper"], "");
    assert!(!library.contains("Compiling"), "{library}");

    f.write("helper/src/lib.rs", "pub fn value() -> u32 { 73 }\n");
    let edited = app();
    assert!(edited.contains("Compiling helper"), "{edited}");
    assert!(edited.contains("Compiling app"), "{edited}");
    run(b"73\n");
    assert!(!app().contains("Compiling"));
}

/// An executable in the debug profile with one path dependency, built by a
/// compiler that has its own built-in suite.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct DebugApp {
    f: Fixture,
    wrapper: std::path::PathBuf,
    daemon: Option<ServingDaemon>,
    /// Whether builds read dependency MIR on first use, as those of a release
    /// compiler do. A test compiler verifies all of it otherwise.
    defer_dependency_mir: bool,
    _staged: scratch::Scratch,
}

/// A daemon on its own socket that stops with the test.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
struct ServingDaemon {
    child: std::process::Child,
    socket: std::path::PathBuf,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl Drop for ServingDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl DebugApp {
    const WRITTEN: &str = "dependency specialization cache write";
    const REUSED: &str = "reused compiled dependency specializations";

    fn new(strategy: &str, helper: &str) -> Self {
        let (staged, wrapper) = staged_compiler(strategy);
        let f = Fixture::new();
        f.write(
            "Cargo.toml",
            &format!(
                "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
                 [dependencies]\nhelper={{path='helper'}}\n\
                 [profile.dev]\npanic='{strategy}'\n"
            ),
        );
        f.write(
            "Cargo.lock",
            "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
             [[package]]\nname='helper'\nversion='0.1.0'\n",
        );
        f.write(
            "helper/Cargo.toml",
            "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
        );
        f.write("helper/src/lib.rs", helper);
        Self {
            f,
            wrapper,
            daemon: None,
            defer_dependency_mir: false,
            _staged: staged,
        }
    }

    /// Makes the helper depend on this version of the registry package `stock`.
    fn stock(&self, version: &str, source: &str) {
        let package =
            format!("cache/registry/src/index.crates.io-1949cf8c6b5b557f/stock-{version}");
        self.f.write(
            &format!("{package}/Cargo.toml"),
            &format!("[package]\nname='stock'\nversion='{version}'\nedition='2024'\n"),
        );
        self.f.write(&format!("{package}/src/lib.rs"), source);
        self.f.write(
            "helper/Cargo.toml",
            "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n\
             [dependencies]\nstock='1'\n",
        );
        self.f.write(
            "Cargo.lock",
            &format!(
                "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n\
                 [[package]]\nname='helper'\nversion='0.1.0'\ndependencies=['stock']\n\
                 [[package]]\nname='stock'\nversion='{version}'\n\
                 source='registry+https://github.com/rust-lang/crates.io-index'\n\
                 checksum='{}'\n",
                "0".repeat(64)
            ),
        );
    }

    /// Sends the later builds to a daemon.
    fn serve(&mut self) {
        use std::io::BufRead;

        static SERVED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = SERVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let socket =
            std::env::temp_dir().join(format!("fxapp-{}-{number}.sock", std::process::id()));
        // A daemon serves only clients that have its environment.
        let mut child = self
            .f
            .environment(Command::new(self.wrapper.with_file_name("fluxc")), "")
            .args(["package-driver", "daemon", "--no-watch"])
            .env_remove("FLUX_BUILTINS_SOURCE")
            .env_remove("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS")
            .env("FLUX_DAEMON_SOCKET", &socket)
            .current_dir(self.f.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.daemon = Some(ServingDaemon { child, socket });
        assert!(line.contains("listening"), "{line}");
    }

    /// Builds `main` and compares the program's output.
    fn build(&self, main: &str, expected: &str) -> String {
        self.f.write("src/main.rs", main);
        let mut command = self.f.command_from(&self.wrapper, &["--timings"], "");
        command
            .env_remove("FLUX_BUILTINS_SOURCE")
            .env_remove("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS")
            .current_dir(self.f.path());
        if self.defer_dependency_mir {
            command.env("FLUX_DEFER_DEPENDENCY_MIR", "1");
        }
        match &self.daemon {
            Some(daemon) => command
                .env_remove("FLUX_DAEMON")
                .env("FLUX_DAEMON_SOCKET", &daemon.socket),
            None => command.env("FLUX_DAEMON", "0"),
        };
        let built = support::process::run(
            &mut command,
            self.f.path(),
            "build",
            Duration::from_secs(120),
        )
        .completed();
        support::oracle::success(&built, "debug build");
        self.f.run(expected.as_bytes());
        let log = String::from_utf8(built.stderr).unwrap();
        assert!(!log.contains("not using the flux daemon"), "{log}");
        assert!(!log.contains("cannot keep shared instances"), "{log}");
        log
    }

    fn writes(&self, main: &str, expected: &str) {
        let log = self.build(main, expected);
        assert!(log.contains(Self::WRITTEN), "{log}");
        assert!(!log.contains(Self::REUSED), "{log}");
    }

    /// Reuses the kept object and returns how many instances it lacked.
    fn reuses(&self, main: &str, expected: &str) -> usize {
        let log = self.build(main, expected);
        assert!(log.contains(Self::REUSED), "{log}");
        assert!(!log.contains(Self::WRITTEN), "{log}");
        let (count, _) = (log.split_once("the kept object lacks "))
            .and_then(|(_, rest)| rest.split_once(' '))
            .unwrap_or_else(|| panic!("{log}"));
        count.parse().unwrap()
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn debug_edits_reuse_the_instances_that_do_not_name_the_edited_crate(strategy: &str) {
    let helper = "use std::collections::{BTreeMap, VecDeque};\n\
         pub struct Row(pub u8, pub u64);\n\
         pub fn queue() -> u64 {\n\
             let mut rows = VecDeque::new();\n\
             for i in 0..40 { rows.push_back(Row(i, 2)); }\n\
             rows.iter().map(|row| row.1).sum()\n\
         }\n\
         pub fn map() -> u64 {\n\
             let mut rows = BTreeMap::new();\n\
             for i in 0..50 { rows.insert(i, Row(i, 3)); }\n\
             rows.values().map(|row| row.1).sum()\n\
         }\n\
         pub fn show<T: std::fmt::Debug>(value: &T) -> String { format!(\"<{value:?}>\") }\n";
    let app = DebugApp::new(strategy, helper);
    let main = |body: &str| format!("fn main() {{ {body} }}\n");
    app.writes(&main("println!(\"{}\", helper::queue());"), "80\n");
    // Nothing is left to compile but the edited function.
    let lacked = app.reuses(&main("println!(\"sum {}\", helper::queue());"), "sum 80\n");
    assert_eq!(lacked, 0);
    // The object serves what the dependency's own object needs, also where
    // nothing called it before.
    app.reuses(&main("println!(\"{}\", helper::map());"), "150\n");
    // A new shared instance is compiled with the crate until the object is
    // built again.
    let lacked = app.reuses(
        &main(
            "let mut v = std::collections::VecDeque::new(); v.push_back([7u16; 3]); \
             println!(\"{} {}\", helper::show(&v), helper::queue());",
        ),
        "<[[7, 7, 7]]> 80\n",
    );
    assert!(lacked > 0);
    // The dependency's code is part of the object's key.
    app.f.write(
        "helper/src/lib.rs",
        &helper
            .replace("Row(i, 2)", "Row(i, 5)")
            .replace("<{value:?}>", "({value:?})"),
    );
    app.writes(
        &main("println!(\"{} {}\", helper::show(&[1u8, 2]), helper::queue());"),
        "([1, 2]) 200\n",
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_private_dependency_edit_links_the_kept_instances_again(strategy: &str) {
    let library = |private: &str, factor: u32| {
        format!(
            "fn private() -> u64 {{ {private} }}\n\
             pub fn value() -> u64 {{ private() }}\n\
             pub fn scale<T: Into<u64>>(value: T) -> u64 {{ value.into() * {factor} }}\n"
        )
    };
    let app = DebugApp::new(strategy, &library("[1u64, 2].iter().sum()", 2));
    let main = |label: &str| {
        format!(
            "fn main() {{\n\
                 let items = vec![helper::value(), helper::scale(5u8)];\n\
                 println!(\"{label} {{items:?}}\");\n\
             }}\n"
        )
    };
    app.writes(&main("a"), "a [3, 10]\n");
    // The executable's own code and the kept instances stay as they are.
    app.f
        .write("helper/src/lib.rs", &library("[1u64, 3].iter().sum()", 2));
    let log = app.build(&main("a"), "a [4, 10]\n");
    assert!(log.contains("Relinked app"), "{log}");
    assert_eq!(app.reuses(&main("b"), "b [4, 10]\n"), 0);
    // This body needs an instance that nothing has compiled before.
    let grown = "std::collections::BTreeSet::from([7u64, 9]).iter().sum()";
    app.f.write("helper/src/lib.rs", &library(grown, 2));
    let log = app.build(&main("b"), "b [16, 10]\n");
    assert!(log.contains("Compiling app"), "{log}");
    // A generic body is code of the kept instances.
    app.f.write("helper/src/lib.rs", &library(grown, 3));
    app.writes(&main("b"), "b [16, 15]\n");
    // An object that does not match the executable's record is not linked.
    let kept = (app.f.path()).join("target/flux/debug/app.dependency-specializations");
    let mut bytes = std::fs::read(&kept).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&kept, bytes).unwrap();
    app.f.write("helper/src/lib.rs", &library("5", 3));
    let log = app.build(&main("b"), "b [5, 15]\n");
    assert!(!log.contains("Relinked app"), "{log}");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_library_edit_keeps_what_registry_packages_determine(strategy: &str) {
    const COMPILED: &str = "registry instance backend";
    let stock = |factor: u32| {
        format!(
            "pub struct Pile<T>(Vec<T>);\n\
             impl<T: Clone + Into<u64>> Pile<T> {{\n\
                 pub fn new(value: T, count: usize) -> Self {{ Pile(vec![value; count]) }}\n\
                 pub fn sum(&self) -> u64 {{\n\
                     let mut sorted: std::collections::BTreeMap<usize, u64> =\n\
                         self.0.iter().cloned().map(Into::into).enumerate().collect();\n\
                     sorted.retain(|_, value| *value != 0);\n\
                     sorted.values().sum::<u64>() * {factor}\n\
                 }}\n\
             }}\n"
        )
    };
    let helper = |seed: u32, factor: u32, kind: &str| {
        format!(
            "#[derive(Clone)] struct Row(u32);\n\
             impl From<Row> for u64 {{ fn from(row: Row) -> u64 {{ u64::from(row.0) }} }}\n\
             fn unused() -> u64 {{ unsafe extern \"C\" {{ fn missing() -> u64; }} unsafe {{ missing() }} }}\n\
             fn seed() -> u32 {{ let seed = {seed}; seed + 1 }}\n\
             pub fn rows() -> u64 {{ stock::Pile::new(Row(seed()), 2).sum() }}\n\
             pub fn plain() -> u64 {{ stock::Pile::new(4{kind}, 3).sum() }}\n\
             pub fn scale<T: Into<u64>>(value: T) -> u64 {{ value.into() * {factor} }}\n"
        )
    };
    let main = |label: &str| {
        format!(
            "fn main() {{\n\
                 println!(\"{label} {{}} {{}} {{}}\", helper::rows(), helper::plain(), \
                     helper::scale(7u16));\n\
             }}\n"
        )
    };
    let app = DebugApp::new(strategy, &helper(1, 2, "u32"));
    app.stock("1.0.0", &stock(1));
    let log = app.build(&main("a"), "a 4 12 14\n");
    assert!(log.contains(COMPILED), "{log}");
    let edit = |source: String, expected: &str| {
        app.f.write("helper/src/lib.rs", &source);
        let log = app.build(&main("a"), expected);
        assert!(!log.contains(COMPILED), "{log}");
        assert!(!log.contains("Compiling stock"), "{log}");
    };
    // A private function, a generic one, and a call of an instance that
    // nothing has used before.
    edit(helper(5, 2, "u32"), "a 12 12 14\n");
    edit(helper(5, 3, "u32"), "a 12 12 21\n");
    edit(helper(5, 3, "u8"), "a 12 12 21\n");
    edit(helper(1, 2, "u32"), "a 4 12 14\n");
    let log = app.build(&main("b"), "b 4 12 14\n");
    assert!(!log.contains(COMPILED), "{log}");
    // Another version of the package makes the part again.
    app.stock("1.0.1", &stock(10));
    let log = app.build(&main("b"), "b 40 120 14\n");
    assert!(log.contains(COMPILED), "{log}");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_library_edit_finds_what_newly_called_package_functions_need(strategy: &str) {
    // The instances of the standard library that these functions use belong to
    // the executable. With so many of them it compiles only what it links.
    // They also call `size` through a shim, which has no body in a library.
    let stock: String = (1..=300)
        .map(|n| {
            format!(
                "pub fn f{n}(count: usize) -> usize {{\n\
                     let mut rows: Vec<[u8; {n}]> = Vec::new();\n\
                     for at in 0..count {{ rows.push([at as u8; {n}]); }}\n\
                     rows.retain(|row| row[0] != 1);\n\
                     rows.iter().map(size).sum()\n\
                 }}\n"
            )
        })
        .chain(["fn size<const N: usize>(_: &[u8; N]) -> usize { N }\n".to_owned()])
        .collect();
    let helper = |calls: &str| {
        format!(
            "#[derive(Clone)] struct Row(u32);\n\
             pub fn total() -> usize {{ vec![Row(1); 2].len() + {calls} }}\n\
             pub fn pass<T>(value: T) -> T {{ value }}\n"
        )
    };
    let main = "fn main() { println!(\"{}\", helper::pass(helper::total())); }\n";
    let mut app = DebugApp::new(strategy, &helper("stock::f3(3)"));
    app.defer_dependency_mir = true;
    app.stock("1.0.0", &stock);
    let compiled = "registry instance backend";
    let log = app.build(main, "8\n");
    assert!(log.contains("specialization probe link"), "{log}");
    assert!(log.contains(compiled), "{log}");
    // The generic function makes each edit change the published hash.
    let mut round = 0;
    let mut edit = |calls: &str, expected: &str| {
        round += 1;
        let source = helper(calls).replace("{ value }", &format!("{{ let _ = {round}; value }}"));
        app.f.write("helper/src/lib.rs", &source);
        let log = app.build(main, expected);
        assert!(!log.contains(compiled), "{log}");
        assert!(
            log.contains("reused 1 loaded dependency archives for app"),
            "{log}"
        );
    };
    edit("stock::f3(4)", "11\n");
    edit("stock::f3(4) + stock::f7(3)", "25\n");
    edit("stock::f7(3)", "16\n");
    edit("stock::f9(2) + stock::f3(3)", "17\n");
    edit("0", "2\n");
    edit("stock::f3(3)", "8\n");
    // One job has no thread for the graph of the instances. It loads the graph
    // after it compiled the executable.
    app.f
        .write("helper/src/lib.rs", &helper("stock::f9(2) + stock::f7(2)"));
    let mut command = (app.f).command_from(&app.wrapper, &["--timings", "-j1"], "");
    command
        .env_remove("FLUX_BUILTINS_SOURCE")
        .env_remove("FLUX_EXPERIMENT_DEBUG_SPECIALIZATIONS")
        .env("FLUX_DAEMON", "0")
        .current_dir(app.f.path());
    let limit = Duration::from_secs(120);
    let built = support::process::run(&mut command, app.f.path(), "one job", limit).completed();
    support::oracle::success(&built, "debug build with one job");
    app.f.run(b"18\n");
    let log = String::from_utf8(built.stderr).unwrap();
    assert!(log.contains("shared instance dependency IR"), "{log}");
    assert!(!log.contains("cannot keep shared instances"), "{log}");
    assert!(!log.contains(compiled), "{log}");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_daemon_links_debug_edits_against_the_dependencies_it_holds(strategy: &str) {
    let library = "pub fn value() -> Vec<u32> { vec![4; 2] }\n\
         pub fn show<T: std::fmt::Debug>(value: T) -> String { format!(\"<{value:?}>\") }\n";
    let mut app = DebugApp::new(strategy, library);
    app.serve();
    let held = "reused native build dependencies for app";
    let main = |label: &str| {
        format!("fn main() {{ println!(\"{label} {{}}\", helper::show(helper::value())); }}\n")
    };
    app.writes(&main("a"), "a <[4, 4]>\n");
    // An archive is trusted by its stamp only when its last change is old.
    std::thread::sleep(Duration::from_secs(3));
    for label in ["b", "c"] {
        let log = app.build(&main(label), &format!("{label} <[4, 4]>\n"));
        assert!(log.contains(held), "{log}");
        assert!(log.contains(DebugApp::REUSED), "{log}");
    }
    // A new body and a new generic function give the crate another archive of
    // the same length.
    let edited = library
        .replace("4; 2", "5; 2")
        .replace("<{value:?}>", "[{value:?}]");
    app.f.write("helper/src/lib.rs", &edited);
    let log = app.build(&main("c"), "c [[5, 5]]\n");
    assert!(!log.contains(held), "{log}");
    std::thread::sleep(Duration::from_secs(3));
    let log = app.build(&main("d"), "d [[5, 5]]\n");
    assert!(log.contains(held), "{log}");
    app.f.write("helper/src/lib.rs", library);
    let log = app.build(&main("d"), "d <[4, 4]>\n");
    assert!(!log.contains(held), "{log}");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn kept_instances_never_hold_code_of_the_edited_crate(strategy: &str) {
    let app = DebugApp::new(
        strategy,
        "pub trait Name { const SIZE: usize; fn name(&self) -> String; }\n\
         impl Name for u8 { const SIZE: usize = 1; fn name(&self) -> String { \"u8\".into() } }\n\
         pub fn twice<T: Name>(value: &T) -> String {\n\
             format!(\"{}{}{}\", value.name(), T::SIZE, value.name())\n\
         }\n\
         pub fn call(f: &dyn Fn(u32) -> u32) -> u32 { f(1) + f(2) }\n\
         pub fn make<T: Default + std::fmt::Debug>() -> String { format!(\"{:?}\", T::default()) }\n",
    );
    // Every part that an edit changes below reaches the program through a
    // generic function or a vtable of the dependency or of `std`.
    let main = |field: &str, size: usize, name: &str, factor: u32, hash: &str| {
        format!(
            "use std::collections::HashMap;\n\
             use std::hash::{{Hash, Hasher}};\n\
             #[derive(Debug, Default, Clone, PartialEq, Eq)]\n\
             struct Own {{ {field}: u16 }}\n\
             impl Hash for Own {{ fn hash<H: Hasher>(&self, h: &mut H) {{ {hash} }} }}\n\
             impl helper::Name for Own {{\n\
                 const SIZE: usize = {size};\n\
                 fn name(&self) -> String {{ \"{name}\".into() }}\n\
             }}\n\
             static HASHED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);\n\
             fn seen() {{ HASHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }}\n\
             fn main() {{\n\
                 let mut map = HashMap::new();\n\
                 map.insert(Own {{ {field}: 3 }}, vec![1u8]);\n\
                 map.entry(Own {{ {field}: 3 }}).or_default().push(2);\n\
                 println!(\"{{map:?}} {{}}\", HASHED.load(std::sync::atomic::Ordering::Relaxed) > 0);\n\
                 println!(\"{{}} {{}}\", helper::twice(&Own::default()), helper::twice(&7u8));\n\
                 println!(\"{{}}\", helper::call(&|x| x * {factor}));\n\
                 println!(\"{{}} {{}}\", helper::make::<Own>(), helper::make::<Vec<Own>>());\n\
                 let mut items = vec![Own {{ {field}: 2 }}, Own {{ {field}: 1 }}];\n\
                 items.sort_by_key(|own| own.{field} * {factor});\n\
                 println!(\"{{items:?}}\");\n\
             }}\n"
        )
    };
    let count = "seen(); h.write_u8(1)";
    app.writes(
        &main("a", 2, "x", 10, count),
        "{Own { a: 3 }: [1, 2]} true\nx2x u81u8\n30\nOwn { a: 0 } []\n\
         [Own { a: 1 }, Own { a: 2 }]\n",
    );
    app.reuses(
        &main("b", 44, "yy", 7, "h.write_u16(self.b)"),
        "{Own { b: 3 }: [1, 2]} false\nyy44yy u81u8\n21\nOwn { b: 0 } []\n\
         [Own { b: 1 }, Own { b: 2 }]\n",
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn kept_instances_use_the_global_allocator_of_the_executable(strategy: &str) {
    let app = DebugApp::new(
        strategy,
        "pub fn list() -> Vec<u32> { (0..10).collect() }\n",
    );
    let main = |count: &str, allocator: &str| {
        format!(
            "use std::alloc::{{GlobalAlloc, Layout, System}};\n\
             use std::sync::atomic::{{AtomicUsize, Ordering}};\n\
             static CALLS: AtomicUsize = AtomicUsize::new(0);\n\
             struct Counting;\n\
             unsafe impl GlobalAlloc for Counting {{\n\
                 unsafe fn alloc(&self, layout: Layout) -> *mut u8 {{\n\
                     CALLS.fetch_add({count}, Ordering::Relaxed);\n\
                     unsafe {{ System.alloc(layout) }}\n\
                 }}\n\
                 unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {{\n\
                     unsafe {{ System.dealloc(at, layout) }}\n\
                 }}\n\
             }}\n\
             {allocator}\n\
             fn main() {{\n\
                 let before = CALLS.load(Ordering::Relaxed);\n\
                 let boxed = Box::new(5u64);\n\
                 let used = CALLS.load(Ordering::Relaxed) - before;\n\
                 println!(\"{{boxed}} {{}} {{used}}\", helper::list().len());\n\
             }}\n"
        )
    };
    app.writes(
        &main("1", "#[global_allocator] static A: Counting = Counting;"),
        "5 10 1\n",
    );
    app.reuses(
        &main("100", "#[global_allocator] static A: Counting = Counting;"),
        "5 10 100\n",
    );
    // Without an allocator of its own the program uses the system's.
    app.reuses(&main("1", "static A: Counting = Counting;"), "5 10 0\n");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn an_edit_that_repeats_many_instances_renews_the_kept_object(strategy: &str) {
    let app = DebugApp::new(strategy, "pub fn one() -> usize { 1 }\n");
    let main = |sizes: std::ops::Range<usize>, first: usize| {
        let lists: String = sizes
            .map(|size| format!("total += std::hint::black_box(vec![[1u8; {size}]; 2]).len();"))
            .collect();
        format!(
            "fn main() {{ let mut total = helper::one() * {first}; {lists} println!(\"{{total}}\"); }}\n"
        )
    };
    app.writes(&main(1..2, 1), "3\n");
    let lacked = app.reuses(&main(1..120, 1), "239\n");
    assert!(lacked > 256, "{lacked}");
    // The next build compiles those instances once more, to keep them.
    app.writes(&main(1..120, 2), "240\n");
    assert_eq!(app.reuses(&main(1..120, 3), "241\n"), 0);
}

/// `fixtures/unwind_kept/expected.txt` is what rustc prints for the program.
/// A panic passes through functions of the kept object, whose cleanups run,
/// and through the body of `Option::map_or` that lowering copies from there.
#[test]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn a_panic_runs_the_cleanups_of_kept_instances() {
    let app = DebugApp::new("unwind", include_str!("fixtures/unwind_kept/helper.rs.txt"));
    let main = include_str!("fixtures/unwind_kept/main.rs.txt");
    let expected = include_str!("fixtures/unwind_kept/expected.txt");
    app.writes(main, expected);
    let edited = main.replace("{name}:", "{name}!");
    assert_eq!(app.reuses(&edited, &expected.replace(':', "!")), 0);
}

/// Runs the tests of kept objects with each panic strategy.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! with_strategies {
    ($($test:ident,)*) => {
        mod abort { $(#[test] fn $test() { super::$test("abort") })* }
        mod unwind { $(#[test] fn $test() { super::$test("unwind") })* }
    };
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
with_strategies! {
    native_executable_reuses_current_dependency_specializations,
    debug_edits_reuse_the_instances_that_do_not_name_the_edited_crate,
    a_private_dependency_edit_links_the_kept_instances_again,
    a_library_edit_keeps_what_registry_packages_determine,
    a_library_edit_finds_what_newly_called_package_functions_need,
    a_daemon_links_debug_edits_against_the_dependencies_it_holds,
    kept_instances_never_hold_code_of_the_edited_crate,
    kept_instances_use_the_global_allocator_of_the_executable,
    an_edit_that_repeats_many_instances_renews_the_kept_object,
}

#[test]
fn check_reports_errors_without_generating_code_and_keeps_build_outputs() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='helper'}\n");
    f.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['helper']\n[[package]]\nname='helper'\nversion='0.1.0'\n");
    // Build scripts still run: the library includes what this one writes.
    // Its link request reaches `app`'s binary, which a check never links.
    f.write("helper/build.rs", "fn main(){println!(\"cargo:rustc-link-lib=m\");let out=std::env::var(\"OUT_DIR\").unwrap();std::fs::write(format!(\"{out}/generated.rs\"),\"pub fn base()->u32{20}\").unwrap();}\n");
    f.write("helper/src/lib.rs", "include!(concat!(env!(\"OUT_DIR\"),\"/generated.rs\"));\npub fn twice(x: u32) -> u32 { x * 2 + base() - 20 }\n");
    f.write(
        "src/lib.rs",
        "pub fn value() -> u32 { helper::twice(21) }\n",
    );
    let main = "fn main() { println!(\"{}\", app::value()); }\n";
    f.write("src/main.rs", main);
    f.write(
        "tests/it.rs",
        "#[test] fn it() { assert_eq!(app::value(), 42); }\n",
    );

    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    for name in ["helper", "app"] {
        assert!(log.contains(&format!("Checking {name}")), "{log}");
    }
    assert!(!log.contains("Compiling"), "{log}");
    assert!(!f.path().join("target/flux/debug/app").exists());
    let (ok, log) = f.check(&[]);
    assert!(ok && !log.contains("Checking"), "{log}");

    // A body edit keeps the library's interface, so its dependents stay fresh.
    f.write("helper/src/lib.rs", "include!(concat!(env!(\"OUT_DIR\"),\"/generated.rs\"));\npub fn twice(x: u32) -> u32 { x + x + base() - 20 }\n");
    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    assert!(
        log.contains("Checking helper")
            && log.contains("Fresh app")
            && !log.contains("Checking app"),
        "{log}"
    );

    for (source, error) in [
        (
            "fn main() { let s = String::new(); let t = s; println!(\"{s}{t}\"); }\n",
            "borrow of moved value",
        ),
        ("unsafe fn f() {}\nfn main() { f(); }\n", "requires unsafe"),
        ("fn mian() {}\n", "`main` function not found"),
    ] {
        f.write("src/main.rs", source);
        let (ok, log) = f.check(&[]);
        assert!(!ok && log.contains(error), "{log}");
    }
    f.write("src/main.rs", main);

    // Tests are checked only on request, with `cfg(test)`.
    f.write(
        "tests/it.rs",
        "#[test] fn it() { let x: u32 = \"text\"; }\n",
    );
    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    let (ok, log) = f.check(&["--tests"]);
    assert!(!ok && log.contains("mismatched types"), "{log}");
    f.write(
        "tests/it.rs",
        "#[test] fn it() { assert_eq!(app::value(), 42); }\n",
    );
    let (ok, log) = f.check(&["--tests"]);
    assert!(ok, "{log}");

    // Builds keep their own artifacts, and checking leaves them fresh.
    f.success(&[], "");
    f.run(b"42\n");
    let (ok, log) = f.check(&[]);
    assert!(ok && !log.contains("Checking"), "{log}");
    let log = f.success(&[], "");
    assert!(!log.contains("Compiling"), "{log}");
}

/// A build checks what it compiles, so the first check after it reads only
/// the root. The archives must pass the build's own freshness rules.
#[test]
fn a_first_check_takes_the_libraries_of_an_earlier_build() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nmiddle={path='middle'}\n");
    f.write("middle/Cargo.toml", "[package]\nname='middle'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n");
    f.write(
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    f.write("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['middle']\n[[package]]\nname='leaf'\nversion='0.1.0'\n[[package]]\nname='middle'\nversion='0.1.0'\ndependencies=['leaf']\n");
    let leaf = "pub fn value() -> u32 { let half = || 10; half() + half() }\n";
    f.write("leaf/src/lib.rs", leaf);
    f.write(
        "middle/src/lib.rs",
        "pub fn twice() -> u32 { leaf::value() * 2 }\n",
    );
    f.write(
        "src/lib.rs",
        "#![warn(arithmetic_overflow)]\npub fn f() -> u8 { let x: u8 = 255; x + 1 }\n",
    );
    f.write(
        "src/main.rs",
        "fn main() { let _ = app::f; println!(\"{}\", middle::twice()); }\n",
    );
    let checked = |log: &str| {
        let mut names: Vec<_> = log
            .lines()
            .filter_map(|line| line.strip_prefix("Checking "))
            .map(str::to_owned)
            .collect();
        names.sort();
        // The library and the binary of `app` share a name.
        names.dedup();
        names.join(" ")
    };
    let target = || f.path().join("target");

    f.success(&[], "");
    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    assert_eq!(checked(&log), "app", "{log}");
    for name in ["leaf", "middle", "app"] {
        assert!(log.contains(&format!("Fresh {name}\n")), "{log}");
    }
    let warning = "warning: this arithmetic operation";
    assert_eq!(log.matches(warning).count(), 1, "{log}");
    let (ok, log) = f.check(&[]);
    assert!(ok && checked(&log).is_empty(), "{log}");
    assert_eq!(log.matches(warning).count(), 1, "{log}");

    // An edited library and what depends on it are checked.
    f.write(
        "leaf/src/lib.rs",
        &leaf.replace("half() + half()", "half() + \"\""),
    );
    let (ok, log) = f.check(&[]);
    assert!(!ok && log.contains("cannot add"), "{log}");
    f.write("leaf/src/lib.rs", "pub fn value() -> u64 { 20 }\n");
    let (ok, log) = f.check(&[]);
    assert!(!ok && log.contains("mismatched types"), "{log}");
    assert_eq!(checked(&log), "leaf middle", "{log}");
    f.write("leaf/src/lib.rs", &leaf.replace("|| 10", "|| 5 + 5"));
    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    assert_eq!(checked(&log), "app leaf middle", "{log}");
    // From here the checked archives serve every check.
    f.success(&[], "");
    f.run(b"40\n");
    f.write("leaf/src/lib.rs", &leaf.replace("|| 10", "|| 6 + 4"));
    let (ok, log) = f.check(&[]);
    assert!(ok, "{log}");
    assert_eq!(checked(&log), "leaf", "{log}");

    // A damaged archive, and one that the edited source outlived, are not used.
    for damage in [true, false] {
        std::fs::remove_dir_all(target()).unwrap();
        f.write("leaf/src/lib.rs", leaf);
        f.success(&[], "");
        if damage {
            let deps = target().join("flux/debug/deps");
            let archive = std::fs::read_dir(deps)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with("leaf-") && name.ends_with(".flib")
                })
                .unwrap();
            let mut bytes = std::fs::read(&archive).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 1;
            std::fs::write(&archive, bytes).unwrap();
        } else {
            f.write("leaf/src/lib.rs", &leaf.replace("|| 10", "|| 7 + 3"));
        }
        let (ok, log) = f.check(&[]);
        assert!(ok, "{log}");
        assert_eq!(checked(&log), "app leaf middle", "{log}");
    }
}
