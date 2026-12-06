//! `flux daemon`: one compiler process that runs `flux build` for clients and
//! keeps what it lowered between builds.
//!
//! A client connects to a socket named after the compiler executable and
//! passes its standard streams, arguments, directory and environment. The
//! daemon runs the build with those streams as its own, so diagnostics,
//! terminal detection and child processes behave as in the client. Requests
//! run one at a time. The daemon refuses a client whose environment differs
//! from its own, because build scripts and `env!` read the environment, and
//! it exits when the compiler or its built-in libraries change on disk.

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

static SERVING: AtomicBool = AtomicBool::new(false);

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
fn socket_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("FLUX_DAEMON_SOCKET") {
        return Ok(PathBuf::from(path));
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    let digest = crate::flib::digest(executable.as_os_str().as_bytes());
    let key: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    Ok(std::env::temp_dir().join(format!("flux-daemon-{key}.sock")))
}

/// Runs `args` in a daemon if one is listening, and returns its exit code.
/// `None` means the caller builds itself.
pub(crate) fn forward(args: &[OsString]) -> Option<ExitCode> {
    if std::env::var_os("FLUX_DAEMON").is_some_and(|value| value == "0") {
        return None;
    }
    let mut stream = UnixStream::connect(socket_path().ok()?).ok()?;
    let request = Request {
        args: args.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
        directory: std::env::current_dir().ok()?.into_os_string().into_vec(),
        environment: std::env::vars_os()
            .map(|(name, value)| (name.into_vec(), value.into_vec()))
            .collect(),
    };
    let request = postcard::to_allocvec(&request).ok()?;
    let (input, output, error) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    let streams = [input.as_fd(), output.as_fd(), error.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    control.push(SendAncillaryMessage::ScmRights(&streams));
    rustix::net::sendmsg(
        &stream,
        &[IoSlice::new(GREETING)],
        &mut control,
        SendFlags::empty(),
    )
    .ok()?;
    stream
        .write_all(&(request.len() as u32).to_le_bytes())
        .ok()?;
    stream.write_all(&request).ok()?;
    let mut answer = [0];
    stream.read_exact(&mut answer).ok()?;
    match answer[0] {
        b'A' => {
            // The build has the streams now. Wait for its exit code.
            let mut code = [0];
            match stream.read_exact(&mut code) {
                Ok(()) => Some(ExitCode::from(code[0])),
                Err(_) => {
                    eprintln!("error: the flux daemon stopped during the build");
                    Some(ExitCode::from(2))
                }
            }
        }
        _ => {
            let mut reason = String::new();
            let _ = stream.read_to_string(&mut reason);
            eprintln!("note: not using the flux daemon: {reason}");
            None
        }
    }
}

/// What a request must match: the daemon's environment and the files that
/// make up the compiler.
struct State {
    environment: BTreeMap<OsString, OsString>,
    files: Vec<(PathBuf, Option<Stamp>)>,
}

type Stamp = (u64, std::time::SystemTime);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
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
    fn differences(&self, request: &Request) -> Vec<String> {
        let theirs = environment(request.environment.iter().map(|(name, value)| {
            (
                OsString::from_vec(name.clone()),
                OsString::from_vec(value.clone()),
            )
        }));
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

/// Removes the socket when the daemon stops.
struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Serves builds until the compiler changes on disk.
pub(crate) fn serve() -> Result<ExitCode, String> {
    let path = socket_path()?;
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
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        match handle(&state, &own, stream) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => eprintln!("flux daemon: {error}"),
        }
    }
    eprintln!("flux daemon: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Runs one request. `Ok(false)` stops the daemon.
fn handle(state: &State, own: &Streams, mut stream: UnixStream) -> Result<bool, String> {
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
    let differences = state.differences(&request);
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
    let result = std::thread::Builder::new()
        .name("flux daemon build".into())
        .stack_size(64 << 20)
        .spawn(move || crate::driver::run_package_args(args))
        .map_err(|e| e.to_string())?
        .join();
    let _ = std::io::stdout().flush();
    let (code, healthy) = match result {
        Ok(code) => (exit_byte(code), true),
        Err(_) => {
            eprintln!("error: the flux daemon panicked and will stop");
            (101, false)
        }
    };
    own.install().map_err(|e| e.to_string())?;
    let _ = stream.write_all(&[code]);
    Ok(healthy)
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
    if received.bytes != GREETING.len() || greeting != *GREETING {
        return Err("a client sent an unknown greeting".into());
    }
    let [input, output, error]: [OwnedFd; 3] = fds
        .try_into()
        .map_err(|_| "a client sent no standard streams")?;
    let mut stream = stream;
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
