//! `flux daemon`: one compiler process that runs `flux build`, `flux check`,
//! `flux run` and `flux test` for clients and keeps what it lowered between
//! builds.
//!
//! A client connects to a socket named after the compiler executable and
//! passes its standard streams, arguments, directory and environment. The
//! daemon runs the build with those streams as its own, so diagnostics,
//! terminal detection and child processes behave as in the client. Requests
//! run one at a time. The daemon refuses a client whose environment differs
//! from its own, because build scripts and `env!` read the environment, and
//! it exits when the compiler or its built-in libraries change on disk.
//!
//! The daemon does not run the programs it builds. `flux run`'s binary and
//! `flux test`'s harnesses come back to the client, which runs them, so a
//! long-running program does not hold the daemon and gets the client's
//! signals. Doctest examples still run in the daemon.
//!
//! Between requests, a watching daemon polls the sources of the local
//! packages its last build planned. Once they have changed and stayed
//! unchanged through a short follow-up poll, it runs that build or check again
//! with its output discarded, so the next one finds its crates fresh. That build
//! still runs in full and prints the result, so output never comes from the
//! background build.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::flib::executable::Stamp;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

const GREETING: &[u8; 8] = b"FLUXD-v1";
/// The largest request a client may send.
const MAX_REQUEST: u32 = 64 << 20;
/// Shell, terminal and session bookkeeping, which differs between a
/// daemon and its clients but does not reach a build.
const IGNORED_VARIABLES: [&str; 13] = [
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "XPC_SERVICE_NAME",
    "XPC_FLAGS",
    "TERM_SESSION_ID",
    "ITERM_SESSION_ID",
    "TMUX_PANE",
    "WINDOWID",
    "KITTY_WINDOW_ID",
    "WEZTERM_PANE",
    "STY",
];

/// How often an idle watching daemon looks at its sources.
const WATCH_INTERVAL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 150_000_000,
};

/// Confirm a save has settled without waiting for another full idle interval.
const WATCH_DEBOUNCE: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 30_000_000,
};

const WATCH_NOW: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 0,
};

static SERVING: AtomicBool = AtomicBool::new(false);

/// The directories of the local packages the last build planned, and its
/// lockfile.
static PLANNED: Mutex<Option<(Vec<PathBuf>, PathBuf)>> = Mutex::new(None);

/// Records the packages a build planned, for the daemon to watch.
pub(crate) fn watch_packages<'a>(manifests: impl Iterator<Item = &'a Path>, lockfile: &Path) {
    if !serving() {
        return;
    }
    let directories = manifests
        .filter_map(Path::parent)
        .map(Path::to_path_buf)
        .collect();
    *PLANNED.lock().unwrap_or_else(PoisonError::into_inner) =
        Some((directories, lockfile.to_path_buf()));
}

/// Whether this process is a daemon, which keeps lowered code between builds.
pub(crate) fn serving() -> bool {
    SERVING.load(Ordering::Relaxed)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Request {
    /// The arguments after `package-driver`.
    args: Vec<Vec<u8>>,
    directory: Vec<u8>,
    environment: Vec<(Vec<u8>, Vec<u8>)>,
}

/// The daemon's socket: `FLUX_DAEMON_SOCKET`, or one named after the
/// compiler executable.
fn socket_path(compiler: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("FLUX_DAEMON_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    let executable = match compiler {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    let digest = crate::flib::digest(executable.as_os_str().as_bytes());
    let key: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    Ok(std::env::temp_dir().join(format!("flux-daemon-{key}.sock")))
}

/// A program that a request runs. The daemon sends it to the client.
#[derive(serde::Serialize, serde::Deserialize)]
struct Deferred {
    program: Vec<u8>,
    args: Vec<Vec<u8>>,
    /// Variables to set, or with `None` to remove.
    environment: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    directory: Option<Vec<u8>>,
    /// The exit code of the request if the program fails; `None` makes the
    /// program's own exit code the request's.
    failure: Option<u8>,
}

/// While the daemon builds a request: the programs it runs.
static DEFERRED: Mutex<Option<Vec<Deferred>>> = Mutex::new(None);

/// While the daemon builds a request, records `command` for the client to
/// run and returns true. Otherwise the caller runs it. `failure` is the
/// request's exit code if the program fails, or `None` to use the
/// program's own.
pub(crate) fn defer(command: &std::process::Command, failure: Option<u8>) -> bool {
    let mut deferred = DEFERRED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(deferred) = deferred.as_mut() else {
        return false;
    };
    let bytes = |s: &std::ffi::OsStr| s.as_bytes().to_vec();
    deferred.push(Deferred {
        program: bytes(command.get_program()),
        args: command.get_args().map(bytes).collect(),
        environment: (command.get_envs())
            .map(|(name, value)| (bytes(name), value.map(bytes)))
            .collect(),
        directory: command.get_current_dir().map(|d| bytes(d.as_os_str())),
        failure,
    });
    true
}

/// Runs the programs a daemon sent back, in order, and returns the
/// request's exit code.
fn run_deferred(programs: Vec<Deferred>) -> ExitCode {
    let mut code = ExitCode::SUCCESS;
    for program in programs {
        let mut command = std::process::Command::new(OsString::from_vec(program.program));
        command.args(program.args.into_iter().map(OsString::from_vec));
        for (name, value) in program.environment {
            match value {
                Some(value) => command.env(OsString::from_vec(name), OsString::from_vec(value)),
                None => command.env_remove(OsString::from_vec(name)),
            };
        }
        if let Some(directory) = program.directory {
            command.current_dir(OsString::from_vec(directory));
        }
        match (command.status(), program.failure) {
            (Ok(status), None) => code = ExitCode::from(crate::build::exit_code(status)),
            (Ok(status), Some(failure)) if !status.success() => code = ExitCode::from(failure),
            (Ok(_), Some(_)) => {}
            (Err(error), _) => {
                eprintln!("error: cannot run {:?}: {error}", command.get_program());
                return ExitCode::from(2);
            }
        }
    }
    code
}

pub(crate) enum Forwarded {
    Finished(ExitCode),
    Declined,
}

/// Asks the compiler's daemon to run a request. The launcher supplies the
/// sibling compiler's path when it connects directly.
pub(crate) fn forward(args: &[OsString], compiler: Option<&Path>) -> Option<Forwarded> {
    if std::env::var_os("FLUX_DAEMON").is_some_and(|value| value == "0") {
        return None;
    }
    if compiler.is_some_and(|path| {
        !path.is_file() || rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_err()
    }) {
        return None;
    }
    let mut stream = UnixStream::connect(socket_path(compiler).ok()?).ok()?;
    let request = Request {
        args: args.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
        directory: std::env::current_dir().ok()?.into_os_string().into_vec(),
        environment: std::env::vars_os()
            .map(|(name, value)| (name.into_vec(), value.into_vec()))
            .collect(),
    };
    let request = postcard::to_allocvec(&request).ok()?;
    let length = u32::try_from(request.len()).ok()?.to_le_bytes();
    let (input, output, error) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    let streams = [input.as_fd(), output.as_fd(), error.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    control.push(SendAncillaryMessage::ScmRights(&streams));
    let mut packet = [
        IoSlice::new(GREETING),
        IoSlice::new(&length),
        IoSlice::new(&request),
    ];
    let sent = rustix::net::sendmsg(&stream, &packet, &mut control, SendFlags::empty()).ok()?;
    let mut parts = packet.as_mut_slice();
    IoSlice::advance_slices(&mut parts, sent);
    for part in parts {
        stream.write_all(part).ok()?;
    }
    let mut answer = [0];
    stream.read_exact(&mut answer).ok()?;
    match answer[0] {
        b'A' => {
            // The build has the streams now. Wait for its exit code.
            let mut code = [0];
            let code = match stream.read_exact(&mut code) {
                Ok(()) if code[0] == 0 => {
                    let mut programs = Vec::new();
                    if stream.read_to_end(&mut programs).is_err() {
                        eprintln!("error: the flux daemon stopped during the build");
                        return Some(Forwarded::Finished(ExitCode::from(2)));
                    }
                    match postcard::from_bytes(&programs) {
                        Ok(programs) => run_deferred(programs),
                        Err(error) => {
                            eprintln!("error: the flux daemon sent a bad answer: {error}");
                            ExitCode::from(2)
                        }
                    }
                }
                Ok(()) => ExitCode::from(code[0]),
                Err(_) => {
                    eprintln!("error: the flux daemon stopped during the build");
                    ExitCode::from(2)
                }
            };
            Some(Forwarded::Finished(code))
        }
        _ => {
            let mut reason = String::new();
            let _ = stream.read_to_string(&mut reason);
            eprintln!("note: not using the flux daemon: {reason}");
            Some(Forwarded::Declined)
        }
    }
}

/// What a request must match: the daemon's environment and the files that
/// make up the compiler.
struct State {
    environment: BTreeMap<OsString, OsString>,
    files: Vec<(PathBuf, Option<Stamp>)>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(Stamp::of(&metadata))
}

fn environment(
    variables: impl Iterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    variables
        .filter(|(name, _)| !IGNORED_VARIABLES.iter().any(|ignored| name == ignored))
        .collect()
}

impl State {
    fn capture() -> Result<Self, String> {
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let files = [
            executable.clone(),
            executable.with_file_name("flux-builtins.flib"),
            executable.with_file_name("flux-builtins-unwind.flib"),
        ]
        .into_iter()
        .map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        })
        .collect();
        Ok(State {
            environment: environment(std::env::vars_os()),
            files,
        })
    }

    fn compiler_changed(&self) -> bool {
        self.files.iter().any(|(path, old)| stamp(path) != *old)
    }

    /// The variables whose values differ, by name.
    fn differences(&self, variables: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<String> {
        let theirs = environment(
            variables
                .into_iter()
                .map(|(name, value)| (OsString::from_vec(name), OsString::from_vec(value))),
        );
        let mut names: Vec<_> = self
            .environment
            .iter()
            .filter(|(name, value)| theirs.get(*name) != Some(value))
            .chain(
                theirs
                    .iter()
                    .filter(|(name, _)| !self.environment.contains_key(*name)),
            )
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

type Sources = Vec<(PathBuf, Option<Stamp>)>;

/// The Rust sources and manifests under `packages`, skipping `target` and
/// hidden directories, with the lockfile and the manifest beside it.
fn sources(packages: &[PathBuf], lockfile: &Path) -> Sources {
    let mut files = vec![lockfile.to_path_buf()];
    if let Some(root) = lockfile.parent() {
        files.push(root.join("Cargo.toml"));
    }
    let mut pending = packages.to_vec();
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let (Ok(kind), name) = (entry.file_type(), entry.file_name()) else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                if name != "target" && !name.as_bytes().starts_with(b".") {
                    pending.push(path);
                }
            } else if name == "Cargo.toml" || path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files.dedup();
    files
        .into_iter()
        .map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        })
        .collect()
}

/// The last build and the sources it saw.
struct Watch {
    args: Vec<OsString>,
    directory: PathBuf,
    packages: Vec<PathBuf>,
    lockfile: PathBuf,
    built: Sources,
    /// The sources at the last poll, while they differ from `built`.
    seen: Option<Sources>,
}

impl Watch {
    /// Watches the build that ran `args` in `directory` from `started`.
    /// Without a plan from it, the previous build's packages are kept if
    /// it ran in the same directory.
    fn after(
        previous: Option<Watch>,
        args: Vec<OsString>,
        directory: PathBuf,
        started: SystemTime,
    ) -> Option<Watch> {
        let planned = PLANNED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (packages, lockfile) = match planned {
            Some(planned) => planned,
            None => {
                let previous = previous.filter(|watch| watch.directory == directory)?;
                (previous.packages, previous.lockfile)
            }
        };
        // A file saved while the build ran may not be in it. Change time
        // catches atomic replacements that preserve modification time.
        let built = sources(&packages, &lockfile)
            .into_iter()
            .map(|(path, stamp)| {
                let stamp = stamp.filter(|stamp| stamp.changed_before(started));
                (path, stamp)
            })
            .collect();
        Some(Watch {
            args,
            directory,
            packages,
            lockfile,
            built,
            seen: None,
        })
    }

    /// Whether the sources differ from the build's and did not change since
    /// the last poll.
    fn settled(&mut self) -> bool {
        let now = sources(&self.packages, &self.lockfile);
        if now == self.built {
            self.seen = None;
            return false;
        }
        let settled = self.seen.as_ref() == Some(&now);
        self.seen = Some(now);
        settled
    }
}

/// Removes the socket when the daemon stops.
struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Serves builds until the compiler changes on disk. A watching daemon
/// builds again in the background after the last build's sources change.
pub(crate) fn serve(watching: bool) -> Result<ExitCode, String> {
    let path = socket_path(None)?;
    if UnixStream::connect(&path).is_ok() {
        return Err(format!(
            "a flux daemon for this compiler is already listening on {}",
            path.display()
        ));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    let _socket = Socket(path.clone());
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    let state = State::capture()?;
    let own = Streams::save().map_err(|e| format!("cannot keep the daemon's streams: {e}"))?;
    SERVING.store(true, Ordering::Relaxed);
    flux_codegen::enable_reuse();
    eprintln!("flux daemon: listening on {}", path.display());
    let mut readiness = [PollFd::new(&listener, PollFlags::IN)];
    let mut watch: Option<Watch> = None;
    let mut timeout = None;
    loop {
        match poll(&mut readiness, timeout) {
            Ok(0) => {
                let Some(current) = watch.as_mut() else {
                    timeout = None;
                    continue;
                };
                if !current.settled() {
                    timeout = Some(if current.seen.is_some() {
                        &WATCH_DEBOUNCE
                    } else {
                        &WATCH_INTERVAL
                    });
                    continue;
                }
                if state.compiler_changed() {
                    break;
                }
                match rebuild(&own, &mut watch) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        eprintln!("flux daemon: {error}");
                        watch = None;
                    }
                }
                timeout = watch.as_ref().map(|_| &WATCH_NOW);
                continue;
            }
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(format!("cannot wait for daemon requests: {error}")),
        }
        let (stream, _) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(format!("cannot accept daemon request: {error}")),
        };
        match handle(&state, &own, stream, watching.then_some(&mut watch)) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => eprintln!("flux daemon: {error}"),
        }
        // Check for saves made during the request as soon as the queue is idle.
        timeout = watch.as_ref().map(|_| &WATCH_NOW);
    }
    eprintln!("flux daemon: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Runs one request. `Ok(false)` stops the daemon.
fn handle(
    state: &State,
    own: &Streams,
    mut stream: UnixStream,
    watch: Option<&mut Option<Watch>>,
) -> Result<bool, String> {
    let (streams, request) = receive(&stream)?;
    let refuse = |stream: &mut UnixStream, reason: &str| {
        let _ = stream.write_all(b"R");
        let _ = stream.write_all(reason.as_bytes());
    };
    if state.compiler_changed() {
        refuse(
            &mut stream,
            "the compiler or its built-in libraries changed; the daemon stopped",
        );
        return Ok(false);
    }
    let differences = state.differences(request.environment);
    if !differences.is_empty() {
        let shown = differences.iter().take(5).cloned().collect::<Vec<_>>();
        let more = differences.len().saturating_sub(shown.len());
        let mut reason = format!("its environment differs in {}", shown.join(", "));
        if more > 0 {
            reason.push_str(&format!(" and {more} more"));
        }
        refuse(&mut stream, &reason);
        return Ok(true);
    }
    let directory = PathBuf::from(OsString::from_vec(request.directory));
    if let Err(error) = std::env::set_current_dir(&directory) {
        refuse(
            &mut stream,
            &format!("cannot enter {}: {error}", directory.display()),
        );
        return Ok(true);
    }
    stream.write_all(b"A").map_err(|e| e.to_string())?;
    streams.install().map_err(|e| e.to_string())?;
    drop(streams);
    crate::flib_build::forget_shown_warnings();
    let args: Vec<_> = request.args.into_iter().map(OsString::from_vec).collect();
    let started = SystemTime::now();
    let (code, healthy, programs) = build(args.clone())?;
    own.install().map_err(|e| e.to_string())?;
    let _ = stream.write_all(&[code]);
    if code == 0 {
        let programs = postcard::to_allocvec(&programs).map_err(|e| e.to_string())?;
        let _ = stream.write_all(&programs);
    }
    // The client reads to EOF before it can exit or start a deferred program.
    drop(stream);
    if let Some(watch) = watch {
        *watch = Watch::after(watch.take(), args, directory, started);
    }
    Ok(healthy)
}

/// Runs the watched build again with its output discarded. `Ok(false)`
/// stops the daemon.
fn rebuild(own: &Streams, watch: &mut Option<Watch>) -> Result<bool, String> {
    let Some(current) = watch.take() else {
        return Ok(true);
    };
    std::env::set_current_dir(&current.directory)
        .map_err(|e| format!("cannot enter {}: {e}", current.directory.display()))?;
    // The daemon's own stderr may be closed; a background build goes on.
    let _ = writeln!(
        std::io::stderr(),
        "flux daemon: sources changed; building {} again",
        current.directory.display()
    );
    Streams::null()
        .and_then(|null| null.install())
        .map_err(|e| e.to_string())?;
    crate::flib_build::forget_shown_warnings();
    let started = SystemTime::now();
    let result = build(current.args.clone());
    own.install().map_err(|e| e.to_string())?;
    // A background build runs no programs.
    let (_, healthy, _) = result?;
    let (args, directory) = (current.args.clone(), current.directory.clone());
    *watch = Watch::after(Some(current), args, directory, started);
    Ok(healthy)
}

/// Runs the package command `args` on a thread of its own, and returns its
/// exit code, whether the daemon can go on, and the programs it would have
/// run.
fn build(args: Vec<OsString>) -> Result<(u8, bool, Vec<Deferred>), String> {
    *DEFERRED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Vec::new());
    let result = std::thread::Builder::new()
        .name("flux daemon build".into())
        .stack_size(64 << 20)
        .spawn(move || crate::driver::run_package_args(args))
        .map(|thread| thread.join());
    let programs = (DEFERRED.lock().unwrap_or_else(PoisonError::into_inner))
        .take()
        .unwrap_or_default();
    let _ = std::io::stdout().flush();
    Ok(match result.map_err(|e| e.to_string())? {
        Ok(code) => (exit_byte(code), true, programs),
        Err(_) => {
            eprintln!("error: the flux daemon panicked and will stop");
            (101, false, Vec::new())
        }
    })
}

fn receive(stream: &UnixStream) -> Result<(Streams, Request), String> {
    let mut greeting = [0; GREETING.len()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        stream,
        &mut [IoSliceMut::new(&mut greeting)],
        &mut control,
        RecvFlags::empty(),
    )
    .map_err(|e| e.to_string())?;
    let mut fds: Vec<OwnedFd> = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(rights) = message {
            fds.extend(rights);
        }
    }
    if received.bytes == 0 || greeting[..received.bytes] != GREETING[..received.bytes] {
        return Err("a client sent an unknown greeting".into());
    }
    let [input, output, error]: [OwnedFd; 3] = fds
        .try_into()
        .map_err(|_| "a client sent no standard streams")?;
    let mut stream = stream;
    stream
        .read_exact(&mut greeting[received.bytes..])
        .map_err(|e| e.to_string())?;
    if greeting != *GREETING {
        return Err("a client sent an unknown greeting".into());
    }
    let mut length = [0; 4];
    stream.read_exact(&mut length).map_err(|e| e.to_string())?;
    let length = u32::from_le_bytes(length);
    if length > MAX_REQUEST {
        return Err("a client sent an oversized request".into());
    }
    let mut bytes = vec![0; length as usize];
    stream.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    let request = postcard::from_bytes(&bytes).map_err(|e| e.to_string())?;
    Ok((
        Streams {
            input,
            output,
            error,
        },
        request,
    ))
}

/// Standard input, output and error.
struct Streams {
    input: OwnedFd,
    output: OwnedFd,
    error: OwnedFd,
}

impl Streams {
    /// Copies of this process's streams that its children do not inherit.
    fn save() -> std::io::Result<Self> {
        let copy = |fd: std::os::fd::BorrowedFd<'_>| {
            rustix::io::fcntl_dupfd_cloexec(fd, 3).map_err(std::io::Error::from)
        };
        Ok(Streams {
            input: copy(std::io::stdin().as_fd())?,
            output: copy(std::io::stdout().as_fd())?,
            error: copy(std::io::stderr().as_fd())?,
        })
    }

    /// Streams that read nothing and discard what is written.
    fn null() -> std::io::Result<Self> {
        let open = || -> std::io::Result<OwnedFd> {
            Ok(std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/null")?
                .into())
        };
        Ok(Streams {
            input: open()?,
            output: open()?,
            error: open()?,
        })
    }

    /// Makes these this process's standard streams.
    fn install(&self) -> std::io::Result<()> {
        rustix::stdio::dup2_stdin(&self.input)?;
        rustix::stdio::dup2_stdout(&self.output)?;
        rustix::stdio::dup2_stderr(&self.error)?;
        Ok(())
    }
}

/// The numeric value of `code`, which [`ExitCode`] does not expose.
fn exit_byte(code: ExitCode) -> u8 {
    (0..=u8::MAX)
        .find(|&value| ExitCode::from(value) == code)
        .unwrap_or(1)
}
