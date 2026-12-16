//! A build reuses the replies of a procedural macro host from an earlier
//! build only while they are what the host would say again: for the same
//! requests in the same order, from the same host executable, and only for
//! a host that cannot read anything else.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// `app`, and one macro crate for each way a reply can depend on something.
struct Package {
    scratch: support::scratch::Scratch,
}

impl Package {
    fn new(name: &str) -> Self {
        let scratch = support::scratch::Scratch::new(
            std::env::temp_dir().join(format!("flux-expansion-reuse-{name}")),
        );
        let package = Self { scratch };
        package.write(
            "Cargo.toml",
            "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\n\
             pure={path='pure'}\nlocated={path='located'}\nreader={path='reader'}\n\
             environment={path='environment'}\n",
        );
        package.write(
            "Cargo.lock",
            "version=4\n[[package]]\nname='app'\nversion='0.1.0'\n\
             dependencies=['environment','located','pure','reader']\n\
             [[package]]\nname='environment'\nversion='0.1.0'\n\
             [[package]]\nname='located'\nversion='0.1.0'\n\
             [[package]]\nname='pure'\nversion='0.1.0'\n\
             [[package]]\nname='reader'\nversion='0.1.0'\n",
        );
        for name in ["pure", "located", "reader", "environment"] {
            package.write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n\
                     [lib]\nproc-macro=true\n"
                ),
            );
        }
        package.pure(0);
        // Reads where its argument is, which no request says.
        package.write(
            "located/src/lib.rs",
            r#"use proc_macro::TokenStream;
#[proc_macro]
pub fn line_of(input: TokenStream) -> TokenStream {
    let span = input.into_iter().next().unwrap().span();
    format!("{}u32", span.line()).parse().unwrap()
}
#[proc_macro]
pub fn plain(_: TokenStream) -> TokenStream { "5u32".parse().unwrap() }
"#,
        );
        // Reads a file flux does not know about.
        package.write(
            "reader/src/lib.rs",
            r#"use proc_macro::TokenStream;
#[proc_macro]
pub fn note(_: TokenStream) -> TokenStream {
    let text = std::fs::read_to_string("note.txt").unwrap();
    format!("{:?}", text.trim()).parse().unwrap()
}
"#,
        );
        // Reads a variable of the process that runs it.
        package.write(
            "environment/src/lib.rs",
            r#"use proc_macro::TokenStream;
#[proc_macro]
pub fn variable(_: TokenStream) -> TokenStream {
    let value = std::env::var("EXPANSION_REUSE_VALUE").unwrap_or_default();
    format!("{value:?}").parse().unwrap()
}
"#,
        );
        package.write("note.txt", "first\n");
        package
    }

    fn root(&self) -> &Path {
        self.scratch.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The macro crate whose replies depend only on its requests so far:
    /// `count!` on its tokens, and `serial!` on how many calls came before.
    fn pure(&self, offset: usize) {
        self.write(
            "pure/src/lib.rs",
            &format!(
                r#"use proc_macro::TokenStream;
use std::sync::atomic::{{AtomicU32, Ordering}};
static NEXT: AtomicU32 = AtomicU32::new(0);
#[proc_macro]
pub fn serial(_: TokenStream) -> TokenStream {{
    format!("{{}}u32", NEXT.fetch_add(1, Ordering::Relaxed)).parse().unwrap()
}}
#[proc_macro]
pub fn count(input: TokenStream) -> TokenStream {{
    format!("{{}}usize", input.into_iter().count() + {offset}).parse().unwrap()
}}
"#
            ),
        );
    }

    /// Builds and runs `app`, with `socket`'s daemon or without one.
    fn build(&self, socket: Option<&Path>, environment: &[(&str, &str)]) -> Built {
        let exchanges = self.root().join("exchanges");
        std::fs::create_dir_all(&exchanges).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .args(["build", "--offline", "-j2", "--manifest-path"])
            .arg(self.root().join("Cargo.toml"))
            .current_dir(self.root())
            .env("TMPDIR", &exchanges)
            .env("FLUX_METADATA_TIMINGS", "1")
            .env_remove("EXPANSION_REUSE_VALUE")
            .env_remove("FLUX_NO_EXPANSION_REUSE")
            .envs(environment.iter().copied());
        match socket {
            Some(socket) => command.env("FLUX_DAEMON_SOCKET", socket),
            None => command.env("FLUX_DAEMON", "0"),
        };
        let output =
            support::process::run(&mut command, self.root(), "build", Duration::from_secs(300))
                .completed();
        support::oracle::success(&output, "build");
        // Each host removes its directory when it ends, before the build does.
        let left: Vec<_> = std::fs::read_dir(&exchanges)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with("flux-local-proc-"))
            .collect();
        assert!(left.is_empty(), "macro hosts left {left:?}");
        let run = Command::new(self.root().join("target/flux/debug/app"))
            .output()
            .unwrap();
        support::oracle::success(&run, "app");
        Built {
            log: String::from_utf8_lossy(&output.stderr).into_owned(),
            printed: String::from_utf8(run.stdout).unwrap().trim().to_owned(),
        }
    }
}

struct Built {
    log: String,
    printed: String,
}

impl Built {
    /// How many requests `app` made of the host of macro crate `name`, as
    /// (answered from recorded replies, answered by the host, sent again to
    /// a host started late).
    fn requests(&self, name: &str) -> (u32, u32, u32) {
        let host = format!("/{name}-");
        let mut total = (0, 0, 0);
        let mut found = false;
        for line in self.log.lines() {
            let Some(rest) = line.strip_prefix("macro host reuse: ") else {
                continue;
            };
            let Some((who, counts)) = rest.split_once(": reused ") else {
                continue;
            };
            if !who.contains(&host) || !who.ends_with(" for app") {
                continue;
            }
            let numbers: Vec<u32> = counts
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .map(|part| part.parse().unwrap())
                .collect();
            // A later line of one session repeats its earlier requests.
            total = (numbers[0], numbers[1], numbers[2]);
            found = true;
        }
        assert!(found, "no requests of {name}:\n{}", self.log);
        total
    }
}

/// A daemon on its own socket.
struct Daemon {
    child: Child,
    socket: PathBuf,
}

impl Daemon {
    fn start(root: &Path, name: &str) -> Self {
        let socket = std::env::temp_dir().join(format!("fxr-{name}-{}.sock", std::process::id()));
        let mut child = Command::new(env!("CARGO_BIN_EXE_fluxc"))
            .args(["package-driver", "daemon", "--no-watch"])
            .env("FLUX_DAEMON_SOCKET", &socket)
            .env("FLUX_METADATA_TIMINGS", "1")
            .env_remove("FLUX_NO_EXPANSION_REUSE")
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
        Self { child, socket }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

const WITHOUT_REUSE: &[(&str, &str)] = &[("FLUX_NO_EXPANSION_REUSE", "1")];

#[test]
fn an_edit_reuses_the_replies_before_the_first_changed_request() {
    let package = Package::new("input");
    let main = |padding: &str, counted: &str, body: u32| {
        package.write(
            "src/main.rs",
            &format!(
                "{padding}const BEFORE: usize = pure::count!(x y);\n\
                 const COUNTED: usize = pure::count!({counted});\n\
                 const AFTER: usize = pure::count!(z);\n\
                 fn body() -> u32 {{ {body} }}\n\
                 fn main() {{ println!(\"{{}} {{}} {{}} {{}}\", BEFORE, COUNTED, AFTER, body()); }}\n"
            ),
        );
    };
    main("", "a b c", 1);
    let first = package.build(None, &[]);
    assert_eq!(first.printed, "2 3 1 1");
    assert_eq!(first.requests("pure"), (0, 3, 0), "{}", first.log);

    // A body edit changes no request.
    main("", "a b c", 2);
    let body = package.build(None, &[]);
    assert_eq!(body.printed, "2 3 1 2");
    assert_eq!(body.requests("pure"), (3, 0, 0), "{}", body.log);

    // Nor does an edit that moves every invocation down the file.
    main("// one\n// two\nfn unused() {}\n", "a b c", 2);
    let moved = package.build(None, &[]);
    assert_eq!(moved.printed, "2 3 1 2");
    assert_eq!(moved.requests("pure"), (3, 0, 0), "{}", moved.log);

    // A changed input is a new request. The host starts for it, receives the
    // request before it again, and answers everything after it.
    main("// one\n// two\nfn unused() {}\n", "a b c d", 2);
    let input = package.build(None, &[]);
    assert_eq!(input.printed, "2 4 1 2");
    assert_eq!(input.requests("pure"), (1, 2, 1), "{}", input.log);

    // The same build without recorded replies prints the same.
    main("// one\n// two\nfn unused() {}\n", "a b c d", 3);
    let live = package.build(None, WITHOUT_REUSE);
    assert_eq!(live.printed, "2 4 1 3");
    assert_eq!(live.requests("pure"), (0, 3, 0), "{}", live.log);
}

#[test]
fn a_changed_invocation_in_another_file_reruns_a_macro_that_keeps_state() {
    let package = Package::new("state");
    package.write(
        "src/main.rs",
        "mod early;\nmod late;\n\
         fn main() { println!(\"{:?} {:?}\", early::SERIALS, late::SERIALS); }\n",
    );
    let early = |calls: usize| {
        let calls: Vec<_> = (0..calls)
            .map(|call| format!("pure::serial!(early {call})"))
            .collect();
        let calls = calls.join(", ");
        package.write(
            "src/early.rs",
            &format!("pub const SERIALS: &[u32] = &[{calls}];\n"),
        );
    };
    package.write(
        "src/late.rs",
        "pub const SERIALS: &[u32] = &[pure::serial!(late 0), pure::serial!(late 1)];\n",
    );
    early(1);
    let first = package.build(None, &[]);
    assert_eq!(first.printed, "[0] [1, 2]");
    assert_eq!(first.requests("pure"), (0, 3, 0), "{}", first.log);

    // `late.rs` is unchanged, but its calls now come after one more call,
    // and the host numbers them by how many came before. Only the reply to
    // the first call of `early.rs` is still the one the host would give.
    early(2);
    let added = package.build(None, &[]);
    assert_eq!(added.printed, "[0, 1] [2, 3]");
    let (reused, expanded, replayed) = added.requests("pure");
    assert_eq!((reused, expanded), (1, 3), "{}", added.log);
    assert_eq!(replayed, 1, "{}", added.log);

    let again = package.build(None, WITHOUT_REUSE);
    assert_eq!(again.printed, "[0, 1] [2, 3]");

    // Back to one call: those replies are still recorded.
    early(1);
    let removed = package.build(None, &[]);
    assert_eq!(removed.printed, "[0] [1, 2]");
    assert_eq!(removed.requests("pure"), (3, 0, 0), "{}", removed.log);
}

#[test]
fn a_changed_macro_crate_answers_every_request_again() {
    let package = Package::new("crate");
    let main = |body: u32| {
        package.write(
            "src/main.rs",
            &format!(
                "const COUNTED: usize = pure::count!(a b c);\n\
                 fn body() -> u32 {{ {body} }}\n\
                 fn main() {{ println!(\"{{}} {{}}\", COUNTED, body()); }}\n"
            ),
        );
    };
    main(1);
    let first = package.build(None, &[]);
    assert_eq!(first.printed, "3 1");
    main(2);
    let reused = package.build(None, &[]);
    assert_eq!(reused.printed, "3 2");
    assert_eq!(reused.requests("pure"), (1, 0, 0), "{}", reused.log);

    package.pure(100);
    let changed = package.build(None, &[]);
    assert_eq!(changed.printed, "103 2");
    assert_eq!(changed.requests("pure"), (0, 1, 0), "{}", changed.log);
}

#[test]
fn a_macro_that_reads_its_place_or_a_file_is_answered_by_its_host() {
    let package = Package::new("place");
    let main = |padding: &str, body: u32| {
        package.write(
            "src/main.rs",
            &format!(
                "{padding}const PLAIN: u32 = located::plain!();\n\
                 const LINE: u32 = located::line_of!(here);\n\
                 const AFTER: u32 = located::plain!();\n\
                 const NOTE: &str = reader::note!();\n\
                 fn body() -> u32 {{ {body} }}\n\
                 fn main() {{ println!(\"{{}} {{}} {{}} {{}} {{}}\", PLAIN, LINE, AFTER, NOTE, body()); }}\n"
            ),
        );
    };
    main("", 1);
    let first = package.build(None, &[]);
    assert_eq!(first.printed, "5 2 5 first 1");

    // The request of `line_of!` is the same two lines further down, and its
    // reply is not. Nothing after it in its session is recorded either,
    // since the host may remember what it read.
    main("\n\n", 2);
    std::fs::write(package.root().join("note.txt"), "second\n").unwrap();
    let moved = package.build(None, &[]);
    assert_eq!(moved.printed, "5 4 5 second 2");
    assert_eq!(moved.requests("located"), (1, 2, 1), "{}", moved.log);
    // A host that can open a file has no recorded replies at all.
    assert_eq!(moved.requests("reader"), (0, 1, 0), "{}", moved.log);

    main("\n\n", 3);
    let again = package.build(None, &[]);
    assert_eq!(again.printed, "5 4 5 second 3");
    assert_eq!(again.requests("located"), (1, 2, 1), "{}", again.log);
    assert_eq!(again.requests("reader"), (0, 1, 0), "{}", again.log);
}

#[test]
fn a_macro_that_reads_a_variable_is_reused_only_with_the_same_variables() {
    let package = Package::new("variable");
    let main = |body: u32| {
        package.write(
            "src/main.rs",
            &format!(
                "const VALUE: &str = environment::variable!();\n\
                 fn body() -> u32 {{ {body} }}\n\
                 fn main() {{ println!(\"{{}} {{}}\", VALUE, body()); }}\n"
            ),
        );
    };
    let one = [("EXPANSION_REUSE_VALUE", "one")];
    let two = [("EXPANSION_REUSE_VALUE", "two")];
    main(1);
    let first = package.build(None, &one);
    assert_eq!(first.printed, "one 1");
    main(2);
    let same = package.build(None, &one);
    assert_eq!(same.printed, "one 2");
    assert_eq!(same.requests("environment"), (1, 0, 0), "{}", same.log);
    main(3);
    let other = package.build(None, &two);
    assert_eq!(other.printed, "two 3");
    assert_eq!(other.requests("environment"), (0, 1, 0), "{}", other.log);
}

#[test]
fn a_daemon_and_a_build_without_one_share_recorded_replies() {
    let package = Package::new("daemon");
    let main = |counted: &str, body: u32| {
        package.write(
            "src/main.rs",
            &format!(
                "const COUNTED: usize = pure::count!({counted});\n\
                 const SERIAL: u32 = pure::serial!();\n\
                 fn body() -> u32 {{ {body} }}\n\
                 fn main() {{ println!(\"{{}} {{}} {{}}\", COUNTED, SERIAL, body()); }}\n"
            ),
        );
    };
    main("a b", 1);
    let daemon = Daemon::start(package.root(), "daemon");
    let first = package.build(Some(&daemon.socket), &[]);
    assert_eq!(first.printed, "2 0 1");
    main("a b", 2);
    let second = package.build(Some(&daemon.socket), &[]);
    assert_eq!(second.printed, "2 0 2");
    main("a b", 3);
    let local = package.build(None, &[]);
    assert_eq!(local.printed, "2 0 3");
    assert_eq!(local.requests("pure"), (2, 0, 0), "{}", local.log);
    // A changed input reaches the daemon's next build too.
    main("a b c", 3);
    let changed = package.build(Some(&daemon.socket), &[]);
    assert_eq!(changed.printed, "3 0 3");
}
