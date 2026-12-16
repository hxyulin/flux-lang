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
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::flib::executable::Stamp;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

const GREETING: &[u8; 8] = b"FLUXD-v2";
const COOKIE_LEN: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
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

/// The variables that reach a build.
pub(crate) fn build_environment() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| !IGNORED_VARIABLES.iter().any(|ignored| name == ignored))
}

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
    flux_driver::session::daemon_serving()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Request {
    /// The arguments after `package-driver`.
    args: Vec<Vec<u8>>,
    directory: Vec<u8>,
    environment: Vec<(Vec<u8>, Vec<u8>)>,
}

enum SocketTarget {
    Explicit(PathBuf),
    Default { dir: PathBuf, path: PathBuf },
}

impl SocketTarget {
    fn path(&self) -> &Path {
        match self {
            Self::Explicit(path) | Self::Default { path, .. } => path,
        }
    }
}

fn current_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn default_runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty() && path.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("fluxd-{}", current_uid()))
}

fn verify_private_dir(dir: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(dir)
        .map_err(|e| format!("cannot inspect daemon directory {}: {e}", dir.display()))?;
    if !metadata.file_type().is_dir() {
        return Err(format!(
            "refusing non-directory daemon runtime path {}",
            dir.display()
        ));
    }
    if metadata.uid() != current_uid() || metadata.mode() & 0o077 != 0 {
        return Err(format!(
            "refusing insecure daemon runtime directory {}",
            dir.display()
        ));
    }
    Ok(())
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(format!(
                "cannot create daemon runtime directory {}: {error}",
                dir.display()
            ));
        }
    }
    verify_private_dir(dir)
}

fn verify_private_socket(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect daemon socket {}: {e}", path.display()))?;
    if !metadata.file_type().is_socket() {
        return Err(format!("not a daemon socket: {}", path.display()));
    }
    if metadata.uid() != current_uid() || metadata.mode() & 0o077 != 0 {
        return Err(format!(
            "refusing insecure daemon socket {}",
            path.display()
        ));
    }
    Ok(())
}

fn verify_private_file(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect daemon file {}: {e}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!(
            "refusing non-regular daemon file {}",
            path.display()
        ));
    }
    if metadata.uid() != current_uid() || metadata.mode() & 0o077 != 0 {
        return Err(format!("refusing insecure daemon file {}", path.display()));
    }
    Ok(())
}

fn verify_peer_uid(stream: &UnixStream) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let cred = rustix::net::sockopt::socket_peercred(stream)
            .map_err(|e| format!("cannot verify daemon peer credentials: {e}"))?;
        if cred.uid != rustix::process::geteuid() {
            return Err("refusing daemon connection from another user".into());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = stream;
    Ok(())
}

fn companion_path(socket: &Path, suffix: &str) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

fn lock_path(socket: &Path) -> PathBuf {
    companion_path(socket, ".lock")
}

fn cookie_path(socket: &Path) -> PathBuf {
    companion_path(socket, ".cookie")
}

fn generate_cookie() -> [u8; COOKIE_LEN] {
    let mut cookie = [0u8; COOKIE_LEN];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom")
        && random.read_exact(&mut cookie).is_ok()
    {
        return cookie;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    if let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) {
        hasher.update(&elapsed.as_nanos().to_le_bytes());
    }
    cookie.copy_from_slice(&hasher.finalize().as_bytes()[..COOKIE_LEN]);
    cookie
}

fn server_proof(cookie: &[u8; COOKIE_LEN]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"flux-daemon-server-v2");
    hasher.update(cookie);
    *hasher.finalize().as_bytes()
}

fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |diff, (&a, &b)| diff | (a ^ b))
            == 0
}

fn write_private_cookie(path: &Path, cookie: &[u8; COOKIE_LEN]) -> Result<(u64, u64), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (temporary, mut file) = loop {
        let name = format!(
            ".fluxd-cookie-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let temporary = parent.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot create daemon cookie: {e}")),
        }
    };
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let cleanup = Cleanup(temporary);
    file.write_all(cookie)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("cannot write daemon cookie: {e}"))?;
    drop(file);
    std::fs::rename(&cleanup.0, path).map_err(|e| format!("cannot install daemon cookie: {e}"))?;
    let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    Ok((metadata.dev(), metadata.ino()))
}

fn read_private_cookie(path: &Path) -> Result<[u8; COOKIE_LEN], String> {
    verify_private_file(path)?;
    let mut bytes = Vec::with_capacity(COOKIE_LEN + 1);
    std::fs::File::open(path)
        .map_err(|e| format!("cannot open daemon cookie: {e}"))?
        .take((COOKIE_LEN + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read daemon cookie: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| "invalid daemon cookie length".into())
}

fn acquire_socket_lock(socket: &Path) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path(socket))
        .map_err(|e| format!("cannot open daemon lockfile: {e}"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!(
            "a flux daemon for this compiler is already listening on {}",
            socket.display()
        )),
        Err(error) => Err(format!("cannot lock daemon socket: {error}")),
    }
}

/// The daemon's socket: `FLUX_DAEMON_SOCKET`, or one in a user-private
/// `0o700` runtime directory named after the compiler executable.
fn socket_target(compiler: Option<&Path>) -> Result<SocketTarget, String> {
    if let Some(path) = std::env::var_os("FLUX_DAEMON_SOCKET") {
        return Ok(SocketTarget::Explicit(PathBuf::from(path)));
    }
    let executable = match compiler {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    let digest = crate::flib::digest(executable.as_os_str().as_bytes());
    let key: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dir = default_runtime_dir();
    let path = dir.join(format!("{key}.sock"));
    Ok(SocketTarget::Default { dir, path })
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
    let target = socket_target(compiler).ok()?;
    if let SocketTarget::Default { dir, .. } = &target {
        verify_private_dir(dir).ok()?;
    }
    let path = target.path();
    verify_private_socket(path).ok()?;
    let cookie = read_private_cookie(&cookie_path(path)).ok()?;
    let mut stream = UnixStream::connect(path).ok()?;
    verify_peer_uid(&stream).ok()?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT)).ok()?;
    let mut hello = [0u8; GREETING.len() + COOKIE_LEN];
    hello[..GREETING.len()].copy_from_slice(GREETING);
    hello[GREETING.len()..].copy_from_slice(&cookie);
    stream.write_all(&hello).ok()?;
    let mut proof = [0u8; 32];
    stream.read_exact(&mut proof).ok()?;
    if !ct_eq(&proof, &server_proof(&cookie)) {
        return None;
    }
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
    stream.set_read_timeout(None).ok()?;
    stream.set_write_timeout(None).ok()?;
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

/// Removes the socket and its cookie when the daemon stops, only if their
/// device and inode still match the ones this daemon created.
struct Socket {
    path: PathBuf,
    dev: u64,
    ino: u64,
    cookie_path: PathBuf,
    cookie_dev: u64,
    cookie_ino: u64,
}

fn remove_if_same_inode(path: &Path, dev: u64, ino: u64) {
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.dev() == dev
        && metadata.ino() == ino
    {
        let _ = std::fs::remove_file(path);
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        remove_if_same_inode(&self.path, self.dev, self.ino);
        remove_if_same_inode(&self.cookie_path, self.cookie_dev, self.cookie_ino);
    }
}

/// Restores the daemon's own standard streams on early return or unwinding.
struct RestoreStreams<'a>(&'a Streams);

impl RestoreStreams<'_> {
    fn restore(self) -> std::io::Result<()> {
        let result = self.0.install();
        std::mem::forget(self);
        result
    }
}

impl Drop for RestoreStreams<'_> {
    fn drop(&mut self) {
        let _ = self.0.install();
    }
}

/// Serves builds until the compiler changes on disk. A watching daemon
/// builds again in the background after the last build's sources change.
pub(crate) fn serve(watching: bool) -> Result<ExitCode, String> {
    let target = socket_target(None)?;
    if let SocketTarget::Default { dir, .. } = &target {
        ensure_private_dir(dir)?;
    }
    let bind_path = target.path();
    let path = std::path::absolute(bind_path).map_err(|e| e.to_string())?;
    let _lock = acquire_socket_lock(&path)?;
    if UnixStream::connect(bind_path).is_ok() {
        return Err(format!(
            "a flux daemon for this compiler is already listening on {}",
            path.display()
        ));
    }
    let _ = std::fs::remove_file(&path);
    let cookie = generate_cookie();
    let cookie_file = cookie_path(&path);
    let (cookie_dev, cookie_ino) = write_private_cookie(&cookie_file, &cookie)?;
    let listener = UnixListener::bind(bind_path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    let socket_meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    let _socket = Socket {
        path: path.clone(),
        dev: socket_meta.dev(),
        ino: socket_meta.ino(),
        cookie_path: cookie_file,
        cookie_dev,
        cookie_ino,
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    let state = State::capture()?;
    let own = Streams::save().map_err(|e| format!("cannot keep the daemon's streams: {e}"))?;
    let _session = flux_driver::session::enter_daemon_serving();
    let _defer_hook = flux_driver::session::install_defer_hook(defer);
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
        match handle(
            &state,
            &own,
            &cookie,
            stream,
            watching.then_some(&mut watch),
        ) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => eprintln!("flux daemon: {error}"),
        }
        // Check for saves made during the request as soon as the queue is idle.
        timeout = watch.as_ref().map(|_| &WATCH_NOW);
    }
    flux_driver::Session::clear_caches();
    eprintln!("flux daemon: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Runs one request. `Ok(false)` stops the daemon.
fn handle(
    state: &State,
    own: &Streams,
    cookie: &[u8; COOKIE_LEN],
    mut stream: UnixStream,
    watch: Option<&mut Option<Watch>>,
) -> Result<bool, String> {
    let (streams, request) = receive(&mut stream, cookie)?;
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
    let restore = RestoreStreams(own);
    streams.install().map_err(|e| e.to_string())?;
    drop(streams);
    let _request_env = flux_metadata::env::OverrideGuard::install(
        request
            .environment
            .into_iter()
            .map(|(name, value)| (OsString::from_vec(name), OsString::from_vec(value))),
    );
    flux_driver::Session::forget_shown_warnings();
    let args: Vec<_> = request.args.into_iter().map(OsString::from_vec).collect();
    let started = SystemTime::now();
    let (code, healthy, programs) = build(args.clone())?;
    restore.restore().map_err(|e| e.to_string())?;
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
    let restore = RestoreStreams(own);
    Streams::null()
        .and_then(|null| null.install())
        .map_err(|e| e.to_string())?;
    flux_driver::Session::forget_shown_warnings();
    let started = SystemTime::now();
    let result = build(current.args.clone());
    restore.restore().map_err(|e| e.to_string())?;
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

fn receive(
    stream: &mut UnixStream,
    cookie: &[u8; COOKIE_LEN],
) -> Result<(Streams, Request), String> {
    receive_with_timeout(stream, cookie, HANDSHAKE_TIMEOUT)
}

fn receive_with_timeout(
    stream: &mut UnixStream,
    cookie: &[u8; COOKIE_LEN],
    timeout: Duration,
) -> Result<(Streams, Request), String> {
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    verify_peer_uid(stream)?;
    let mut hello = [0u8; GREETING.len() + COOKIE_LEN];
    stream.read_exact(&mut hello).map_err(|e| e.to_string())?;
    if &hello[..GREETING.len()] != GREETING {
        return Err("a client sent an unknown greeting".into());
    }
    if !ct_eq(&hello[GREETING.len()..], cookie) {
        return Err("a client failed daemon authentication".into());
    }
    stream
        .write_all(&server_proof(cookie))
        .map_err(|e| e.to_string())?;
    let mut greeting = [0; GREETING.len()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        &*stream,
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
    stream.set_read_timeout(None).map_err(|e| e.to_string())?;
    stream.set_write_timeout(None).map_err(|e| e.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fxd-t-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn private_runtime_dir_enforces_mode_and_rejects_symlinks() {
        let root = scratch_dir("dir");
        let runtime = root.join("runtime");
        ensure_private_dir(&runtime).unwrap();
        let meta = std::fs::symlink_metadata(&runtime).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_eq!(meta.uid(), current_uid());

        // Group/world-accessible directory must be refused.
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify_private_dir(&runtime).is_err());

        // Symlink to a 0o700 directory must also be refused.
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&runtime, &link).unwrap();
        assert!(verify_private_dir(&link).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn socket_lock_prevents_concurrent_daemons_and_inode_drop_protects_replacement() {
        let root = scratch_dir("lock");
        let sock = root.join("d.sock");
        let lock = acquire_socket_lock(&sock).unwrap();
        assert!(acquire_socket_lock(&sock).is_err());
        drop(lock);
        let _relocked = acquire_socket_lock(&sock).unwrap();

        let cookie = cookie_path(&sock);
        let (cookie_dev, cookie_ino) = write_private_cookie(&cookie, &generate_cookie()).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let meta = std::fs::symlink_metadata(&sock).unwrap();
        let guard = Socket {
            path: sock.clone(),
            dev: meta.dev(),
            ino: meta.ino(),
            cookie_path: cookie.clone(),
            cookie_dev,
            cookie_ino,
        };
        drop(listener);
        // Simulate another process replacing both files with new inodes.
        std::fs::remove_file(&sock).unwrap();
        let replacement = UnixListener::bind(&sock).unwrap();
        write_private_cookie(&cookie, &generate_cookie()).unwrap();
        drop(guard);
        assert!(sock.exists(), "drop removed a replaced socket inode");
        assert!(cookie.exists(), "drop removed a replaced cookie inode");

        // Matching inode is removed on drop.
        let meta2 = std::fs::symlink_metadata(&sock).unwrap();
        let cmeta2 = std::fs::symlink_metadata(&cookie).unwrap();
        drop(replacement);
        let guard2 = Socket {
            path: sock.clone(),
            dev: meta2.dev(),
            ino: meta2.ino(),
            cookie_path: cookie.clone(),
            cookie_dev: cmeta2.dev(),
            cookie_ino: cmeta2.ino(),
        };
        drop(guard2);
        assert!(!sock.exists());
        assert!(!cookie.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn receive_times_out_on_stalled_client_and_rejects_bad_cookie() {
        let cookie = generate_cookie();
        let (mut server, _stalled_client) = UnixStream::pair().unwrap();
        let err = receive_with_timeout(&mut server, &cookie, Duration::from_millis(50))
            .err()
            .expect("stalled client must time out");
        assert!(!err.is_empty());

        let (mut server, mut bad_client) = UnixStream::pair().unwrap();
        let mut wrong = [0u8; GREETING.len() + COOKIE_LEN];
        wrong[..GREETING.len()].copy_from_slice(GREETING);
        wrong[GREETING.len()..].copy_from_slice(&cookie);
        wrong[GREETING.len()] ^= 0xff;
        bad_client.write_all(&wrong).unwrap();
        let err = receive_with_timeout(&mut server, &cookie, Duration::from_millis(200))
            .err()
            .expect("wrong cookie must be rejected");
        assert!(err.contains("authentication"), "{err}");
    }

    #[test]
    fn private_socket_and_cookie_reject_group_readable_modes() {
        let root = scratch_dir("perm");
        let sock = root.join("d.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(verify_private_socket(&sock).is_err());
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(verify_private_socket(&sock).is_ok());

        let cookie_file = cookie_path(&sock);
        let cookie = generate_cookie();
        write_private_cookie(&cookie_file, &cookie).unwrap();
        assert_eq!(read_private_cookie(&cookie_file).unwrap(), cookie);
        std::fs::set_permissions(&cookie_file, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read_private_cookie(&cookie_file).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
