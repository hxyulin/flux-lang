//! Native Unix process creation with owned pipe endpoints.
use crate::alloc_crate::collections::BTreeMap;
use crate::alloc_crate::vec::Vec;
use crate::ffi::{CString, OsStr, OsString};
use crate::fs::File;
use crate::io::{self, Error, ErrorKind, Read, Write};
use crate::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use crate::path::{Path, PathBuf};
use core::ffi::{c_char, c_void};

mod native {
    use super::{c_char, c_void};
    #[cfg(target_os = "macos")]
    pub type SpawnActions = *mut c_void;
    #[cfg(target_os = "linux")]
    pub type SpawnActions = [u64; 10];
    #[cfg(target_os = "macos")]
    pub type SpawnAttributes = *mut c_void;
    #[cfg(target_os = "linux")]
    pub type SpawnAttributes = [u64; 42];
    #[cfg(target_os = "macos")]
    pub type SignalSet = u32;
    #[cfg(target_os = "linux")]
    pub type SignalSet = [u64; 16];
    #[cfg(target_os = "macos")]
    type PollCount = u32;
    #[cfg(target_os = "linux")]
    type PollCount = usize;
    #[cfg(target_os = "macos")]
    pub const DUPLICATE_CLOEXEC: i32 = 67;
    #[cfg(target_os = "linux")]
    pub const DUPLICATE_CLOEXEC: i32 = 1030;
    // glibc x86-64 ABI: actions 80/8, attributes 336/8, sigset_t 128/8.
    // These opaque records are initialized and destroyed only by libc.
    pub fn empty_actions() -> SpawnActions {
        #[cfg(target_os = "macos")] { core::ptr::null_mut() }
        #[cfg(target_os = "linux")] { [0; 10] }
    }
    pub fn empty_attributes() -> SpawnAttributes {
        #[cfg(target_os = "macos")] { core::ptr::null_mut() }
        #[cfg(target_os = "linux")] { [0; 42] }
    }
    #[repr(C)]
    pub struct PollFd { pub fd: i32, pub events: i16, pub revents: i16 }
    #[cfg(target_os = "linux")]
    #[repr(C)]
    pub struct Timespec { pub secs: i64, pub nanos: i64 }
    unsafe extern "C" {
        pub fn fcntl(descriptor: i32, command: i32, ...) -> i32;
        pub fn fork() -> i32;
        pub fn dup2(source: i32, target: i32) -> i32;
        pub fn chdir(path: *const c_char) -> i32;
        pub fn setuid(uid: u32) -> i32;
        pub fn setgid(gid: u32) -> i32;
        #[cfg(target_os = "macos")]
        pub fn setgroups(count: i32, groups: *const u32) -> i32;
        #[cfg(target_os = "linux")]
        pub fn setgroups(count: usize, groups: *const u32) -> i32;
        pub fn setpgid(pid: i32, group: i32) -> i32;
        pub fn execve(path: *const c_char, arguments: *const *mut c_char, environment: *const *mut c_char) -> i32;
        pub fn signal(signal: i32, handler: usize) -> usize;
        pub fn read(fd: i32, buffer: *mut c_void, count: usize) -> isize;
        pub fn write(fd: i32, buffer: *const c_void, count: usize) -> isize;
        pub fn writev(fd: i32, buffers: *const crate::io::IoSlice<'_>, count: i32) -> isize;
        pub fn _exit(status: i32) -> !;
        pub fn poll(descriptors: *mut PollFd, count: PollCount, timeout: i32) -> i32;
        pub fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        pub fn kill(pid: i32, signal: i32) -> i32;
        pub fn posix_spawn(pid: *mut i32, path: *const c_char, actions: *const SpawnActions, attributes: *const SpawnAttributes, arguments: *const *mut c_char, environment: *const *mut c_char) -> i32;
        pub fn posix_spawn_file_actions_init(actions: *mut SpawnActions) -> i32;
        pub fn posix_spawn_file_actions_destroy(actions: *mut SpawnActions) -> i32;
        pub fn posix_spawn_file_actions_adddup2(actions: *mut SpawnActions, source: i32, target: i32) -> i32;
        #[cfg(target_os = "macos")]
        pub fn posix_spawn_file_actions_addinherit_np(actions: *mut SpawnActions, descriptor: i32) -> i32;
        pub fn posix_spawn_file_actions_addchdir_np(actions: *mut SpawnActions, path: *const c_char) -> i32;
        pub fn posix_spawnattr_init(attributes: *mut SpawnAttributes) -> i32;
        pub fn posix_spawnattr_destroy(attributes: *mut SpawnAttributes) -> i32;
        pub fn posix_spawnattr_setflags(attributes: *mut SpawnAttributes, flags: i16) -> i32;
        pub fn posix_spawnattr_setsigdefault(attributes: *mut SpawnAttributes, signals: *const SignalSet) -> i32;
        #[cfg(target_os = "linux")]
        pub fn sigemptyset(set: *mut SignalSet) -> i32;
        #[cfg(target_os = "linux")]
        pub fn sigaddset(set: *mut SignalSet, signal: i32) -> i32;
        #[cfg(target_os = "linux")]
        pub fn pthread_sigmask(how: i32, set: *const SignalSet, old: *mut SignalSet) -> i32;
        #[cfg(target_os = "linux")]
        pub fn sigpending(set: *mut SignalSet) -> i32;
        #[cfg(target_os = "linux")]
        pub fn sigtimedwait(set: *const SignalSet, info: *mut c_void, time: *const Timespec) -> i32;
    }
}
fn error_code(code: i32) -> io::Result<()> { if code == 0 { Ok(()) } else { Err(Error::from_raw_os_error(code)) } }
fn c_string(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_encoded_bytes().to_vec()).map_err(|_| ErrorKind::InvalidInput.into())
}

/// The native wait status of a child process.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct ExitStatus(i32);
impl ExitStatus {
    pub fn success(&self) -> bool { self.0 == 0 }
    pub fn code(&self) -> Option<i32> { if self.0 & 0x7f == 0 { Some((self.0 >> 8) as u8 as i32) } else { None } }
}
impl core::fmt::Debug for ExitStatus {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "ExitStatus(unix_wait_status({}))", self.0) }
}
impl core::fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if let Some(code) = self.code() { return write!(f, "exit status: {code}"); }
        if self.continued() { return f.write_str("continued (WIFCONTINUED)"); }
        if let Some(signal) = self.signal() {
            write!(f, "signal: {signal}")?;
            if let Some(name) = signal_name(signal) { write!(f, " ({name})")?; }
            if self.core_dumped() { f.write_str(" (core dumped)")?; }
            return Ok(());
        }
        if let Some(signal) = self.stopped_signal() { return write!(f, "stopped (not terminated) by signal: {signal}"); }
        write!(f, "unrecognised wait status: {} {:#x}", self.0, self.0)
    }
}
fn signal_name(signal: i32) -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    let names = ["", "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT", "SIGEMT", "SIGFPE", "SIGKILL", "SIGBUS", "SIGSEGV", "SIGSYS", "SIGPIPE", "SIGALRM", "SIGTERM", "SIGURG", "SIGSTOP", "SIGTSTP", "SIGCONT", "SIGCHLD", "SIGTTIN", "SIGTTOU", "SIGIO", "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGINFO", "SIGUSR1", "SIGUSR2"];
    #[cfg(target_os = "linux")]
    let names = ["", "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT", "SIGBUS", "SIGFPE", "SIGKILL", "SIGUSR1", "SIGSEGV", "SIGUSR2", "SIGPIPE", "SIGALRM", "SIGTERM", "SIGSTKFLT", "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP", "SIGTTIN", "SIGTTOU", "SIGURG", "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO", "SIGPWR", "SIGSYS"];
    if signal > 0 { names.get(signal as usize).copied() } else { None }
}
mod sealed {
    pub trait Sealed {}
    impl Sealed for super::ExitStatus {}
}
/// Unix operations on the raw status returned by waitpid.
pub trait ExitStatusExt: sealed::Sealed {
    fn from_raw(raw: i32) -> Self;
    fn into_raw(self) -> i32;
    fn signal(&self) -> Option<i32>;
    fn core_dumped(&self) -> bool;
    fn stopped_signal(&self) -> Option<i32>;
    fn continued(&self) -> bool;
}
impl ExitStatusExt for ExitStatus {
    fn from_raw(raw: i32) -> Self { Self(raw) }
    fn into_raw(self) -> i32 { self.0 }
    fn signal(&self) -> Option<i32> { let signal = self.0 & 0x7f; if signal != 0 && signal != 0x7f { Some(signal) } else { None } }
    fn core_dumped(&self) -> bool { self.signal().is_some() && self.0 & 0x80 != 0 }
    fn stopped_signal(&self) -> Option<i32> {
        #[cfg(target_os = "macos")]
        { if self.0 & 0x7f == 0x7f && !self.continued() { Some(self.0 >> 8) } else { None } }
        #[cfg(target_os = "linux")]
        { if self.0 & 0xff == 0x7f { Some((self.0 >> 8) & 0xff) } else { None } }
    }
    fn continued(&self) -> bool {
        #[cfg(target_os = "macos")]
        { self.0 & 0x7f == 0x7f && self.0 >> 8 == 0x13 }
        #[cfg(target_os = "linux")]
        { self.0 == 0xffff }
    }
}

/// The collected output and termination status of a child.
#[derive(Clone, PartialEq, Eq)]
pub struct Output { pub status: ExitStatus, pub stdout: Vec<u8>, pub stderr: Vec<u8> }
struct DebugBytes<'a>(&'a [u8]);
impl core::fmt::Debug for DebugBytes<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match core::str::from_utf8(self.0) { Ok(text) => core::fmt::Debug::fmt(text, f), Err(_) => core::fmt::Debug::fmt(self.0, f) }
    }
}
impl core::fmt::Debug for Output {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("Output").field("status", &self.status).field("stdout", &DebugBytes(&self.stdout)).field("stderr", &DebugBytes(&self.stderr)).finish() }
}

enum Stream { Inherit, Null, Pipe, File(File), StandardFd(RawFd) }
/// The child endpoint configuration for a standard stream.
pub struct Stdio { stream: Stream }
impl Stdio {
    pub fn inherit() -> Self { Self { stream: Stream::Inherit } }
    pub fn null() -> Self { Self { stream: Stream::Null } }
    pub fn piped() -> Self { Self { stream: Stream::Pipe } }
}
impl From<File> for Stdio { fn from(file: File) -> Self { Self { stream: Stream::File(file) } } }
impl FromRawFd for Stdio {
    unsafe fn from_raw_fd(fd: RawFd) -> Self {
        // SAFETY: the caller transfers ownership of a valid descriptor.
        Self::from(unsafe { File::from_raw_fd(fd) })
    }
}
impl From<OwnedFd> for Stdio {
    fn from(fd: OwnedFd) -> Self {
        Self::from(File::from(fd))
    }
}
impl From<io::PipeReader> for Stdio {
    fn from(reader: io::PipeReader) -> Self { Self::from(OwnedFd::from(reader)) }
}
impl From<io::PipeWriter> for Stdio {
    fn from(writer: io::PipeWriter) -> Self { Self::from(OwnedFd::from(writer)) }
}
impl From<io::Stdout> for Stdio {
    fn from(stream: io::Stdout) -> Self { Self { stream: Stream::StandardFd(stream.as_raw_fd()) } }
}
impl From<io::Stderr> for Stdio {
    fn from(stream: io::Stderr) -> Self { Self { stream: Stream::StandardFd(stream.as_raw_fd()) } }
}
pub struct ChildStdin {
    file: File,
    #[cfg(target_os = "macos")]
    write_lock: crate::sync::Mutex<()>,
}
pub struct ChildStdout { file: File }
pub struct ChildStderr { file: File }

macro_rules! child_pipe_conversions {
    ($pipe:ident, $from_file:expr) => {
        impl From<$pipe> for Stdio {
            fn from(pipe: $pipe) -> Self { Self::from(pipe.file) }
        }
        impl AsRawFd for $pipe {
            fn as_raw_fd(&self) -> RawFd { self.file.as_raw_fd() }
        }
        impl IntoRawFd for $pipe {
            fn into_raw_fd(self) -> RawFd { self.file.into_raw_fd() }
        }
        impl From<$pipe> for OwnedFd {
            fn from(pipe: $pipe) -> Self { pipe.file.into() }
        }
        impl From<OwnedFd> for $pipe {
            fn from(fd: OwnedFd) -> Self { ($from_file)(fd.into()) }
        }
    };
}
child_pipe_conversions!(ChildStdin, ChildStdin::from_file);
child_pipe_conversions!(ChildStdout, |file| ChildStdout { file });
child_pipe_conversions!(ChildStderr, |file| ChildStderr { file });

#[cfg(target_os = "linux")]
fn sigpipe_set() -> io::Result<native::SignalSet> {
    let mut signals = [0u64; 16];
    // SAFETY: signals is aligned storage for glibc's 128-byte sigset_t.
    unsafe {
        if native::sigemptyset(&mut signals) < 0 || native::sigaddset(&mut signals, 13) < 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(signals)
}

#[cfg(target_os = "linux")]
fn without_sigpipe(write: impl FnOnce() -> io::Result<usize>) -> io::Result<usize> {
    let signals = sigpipe_set()?;
    let mut previous = [0u64; 16];
    // SAFETY: block SIGPIPE only on this thread and retain its original mask.
    unsafe { error_code(native::pthread_sigmask(0, &signals, &mut previous))?; }
    let result = (|| {
        let mut pending = [0u64; 16];
        // SAFETY: pending has the complete native sigset_t layout.
        if unsafe { native::sigpending(&mut pending) } < 0 { return Err(Error::last_os_error()); }
        let was_pending = pending[0] & (1 << 12) != 0;
        let result = write();
        if !was_pending && result.as_ref().is_err_and(|error| error.kind() == ErrorKind::BrokenPipe) {
            let zero = native::Timespec { secs: 0, nanos: 0 };
            loop {
                // SAFETY: consume only a newly pending SIGPIPE while blocked.
                // A zero timeout also handles inherited SIG_IGN (no pending signal).
                let signal = unsafe { native::sigtimedwait(&signals, core::ptr::null_mut(), &zero) };
                if signal >= 0 || Error::last_os_error().kind() != ErrorKind::Interrupted { break; }
            }
        }
        result
    })();
    // SAFETY: restore this thread's exact pre-write mask on both success and error.
    unsafe { error_code(native::pthread_sigmask(2, &previous, core::ptr::null_mut()))?; }
    result
}

impl ChildStdin {
    fn from_file(file: File) -> Self {
        Self {
            file,
            #[cfg(target_os = "macos")]
            write_lock: crate::sync::Mutex::new(()),
        }
    }

    fn write_shared(&self, write: impl FnOnce() -> io::Result<usize>) -> io::Result<usize> {
        #[cfg(target_os = "macos")]
        {
            let _guard = self.write_lock.lock().unwrap_or_else(|error| error.into_inner());
            let descriptor = self.file.raw_fd();
            // SAFETY: Darwin's descriptor-local flags suppress SIGPIPE only for
            // this serialized write. Restore the flag before an endpoint can be
            // transferred to another child's stdout, which must retain SIGPIPE.
            let previous = unsafe { native::fcntl(descriptor, 74) };
            if previous < 0 { return Err(Error::last_os_error()); }
            // SAFETY: descriptor remains live and exclusively owned by this handle.
            if unsafe { native::fcntl(descriptor, 73, 1i32) } < 0 { return Err(Error::last_os_error()); }
            let result = write();
            // SAFETY: this restores the exact original descriptor-local policy.
            if unsafe { native::fcntl(descriptor, 73, previous) } < 0 && result.is_ok() { return Err(Error::last_os_error()); }
            result
        }
        #[cfg(target_os = "linux")]
        { without_sigpipe(write) }
    }
}

impl Write for ChildStdin {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> { (&*self).write(bytes) }
    fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        (&*self).write_vectored(buffers)
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl Write for &ChildStdin {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_shared(|| (&self.file).write(bytes))
    }
    fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.write_shared(|| {
            // Darwin and Linux accept at most 1024 vectors. IoSlice has the
            // native iovec layout and keeps each buffer alive during the call.
            let count = buffers.len().min(1024) as i32;
            // SAFETY: the descriptor and all buffers remain live for writev.
            let result = unsafe { native::writev(self.file.raw_fd(), buffers.as_ptr(), count) };
            if result < 0 { Err(Error::last_os_error()) } else { Ok(result as usize) }
        })
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
impl Read for ChildStdout { fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> { self.file.read(bytes) } }
impl Read for ChildStderr { fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> { self.file.read(bytes) } }

/// A running child. Dropping the handle closes its pipes but does not wait or kill.
pub struct Child { pub stdin: Option<ChildStdin>, pub stdout: Option<ChildStdout>, pub stderr: Option<ChildStderr>, pid: i32, status: Option<ExitStatus> }
impl Child {
    pub fn id(&self) -> u32 { self.pid as u32 }
    pub fn kill(&mut self) -> io::Result<()> {
        if self.status.is_some() { return Ok(()); }
        // SAFETY: pid is the unreaped child created by this handle; SIGKILL is 9.
        if unsafe { native::kill(self.pid, 9) } == 0 { Ok(()) } else { Err(Error::last_os_error()) }
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> { drop(self.stdin.take()); self.wait_inner(0)?.ok_or_else(|| ErrorKind::Other.into()) }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> { self.wait_inner(1) }
    fn wait_inner(&mut self, options: i32) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status { return Ok(Some(status)); }
        loop {
            let mut raw = 0;
            // SAFETY: this handle owns the specific unreaped child PID and raw
            // supplies initialized writable storage for the native wait status.
            let result = unsafe { native::waitpid(self.pid, &mut raw, options) };
            if result == 0 { return Ok(None); }
            if result > 0 { let status = ExitStatus(raw); self.status = Some(status); return Ok(Some(status)); }
            let error = Error::last_os_error(); if error.kind() != ErrorKind::Interrupted { return Err(error); }
        }
    }
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let stdout = self.stdout.take().map(|pipe| pipe.file);
        let stderr = self.stderr.take().map(|pipe| pipe.file);
        match collect_output(stdout, stderr) {
            Ok((stdout, stderr)) => Ok(Output { status: self.wait()?, stdout, stderr }),
            Err(error) => { let _ = self.kill(); let _ = self.wait(); Err(error) }
        }
    }
}

fn collect_output(mut stdout: Option<File>, mut stderr: Option<File>) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new(); let mut err = Vec::new();
    let mut buffer = [0u8; 8192];
    while stdout.is_some() || stderr.is_some() {
        let mut fds = [native::PollFd { fd: stdout.as_ref().map_or(-1, |file| file.raw_fd()), events: 1, revents: 0 }, native::PollFd { fd: stderr.as_ref().map_or(-1, |file| file.raw_fd()), events: 1, revents: 0 }];
        // SAFETY: fds has exactly two writable native pollfd records, each with
        // a live owned descriptor or -1 (ignored by poll). No timeout is imposed.
        let result = unsafe { native::poll(fds.as_mut_ptr(), 2, -1) };
        if result < 0 { let error = Error::last_os_error(); if error.kind() == ErrorKind::Interrupted { continue; } return Err(error); }
        for index in 0..2 {
            let ready = fds[index].revents;
            if ready & 0x20 != 0 { return Err(Error::from_raw_os_error(9)); }
            if ready & (1 | 8 | 16) == 0 { continue; }
            let (file, bytes) = if index == 0 { (&mut stdout, &mut out) } else { (&mut stderr, &mut err) };
            if let Some(stream) = file.as_mut() {
                match stream.read(&mut buffer) {
                    Ok(0) => { *file = None; }
                    Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                    Err(error) => { if error.kind() != ErrorKind::Interrupted { return Err(error); } }
                }
            }
        }
    }
    Ok((out, err))
}

/// The arguments of a [`Command`], from [`Command::get_args`].
#[derive(Debug)]
pub struct CommandArgs<'a> { inner: core::slice::Iter<'a, OsString> }
impl<'a> Iterator for CommandArgs<'a> {
    type Item = &'a OsStr;
    fn next(&mut self) -> Option<&'a OsStr> { self.inner.next().map(|arg| arg.as_os_str()) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a> ExactSizeIterator for CommandArgs<'a> { fn len(&self) -> usize { self.inner.len() } }

/// The environment changes of a [`Command`], from [`Command::get_envs`].
#[derive(Debug)]
pub struct CommandEnvs<'a> { inner: crate::alloc_crate::collections::btree_map::Iter<'a, OsString, Option<OsString>> }
impl<'a> Iterator for CommandEnvs<'a> {
    type Item = (&'a OsStr, Option<&'a OsStr>);
    fn next(&mut self) -> Option<(&'a OsStr, Option<&'a OsStr>)> {
        self.inner.next().map(|(name, value)| (name.as_os_str(), value.as_ref().map(|value| value.as_os_str())))
    }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a> ExactSizeIterator for CommandEnvs<'a> { fn len(&self) -> usize { self.inner.len() } }

/// A reusable child-process description. Environment changes never mutate the parent.
pub struct Command {
    program: OsString,
    argument_zero: Option<OsString>,
    arguments: Vec<OsString>, environment: BTreeMap<OsString, Option<OsString>>, clear_environment: bool,
    directory: Option<PathBuf>, stdin: Option<Stdio>, stdout: Option<Stdio>, stderr: Option<Stdio>,
    user_id: Option<u32>,
    group_id: Option<u32>,
    process_group: Option<i32>,
    before_exec: Vec<crate::boxed::Box<dyn FnMut() -> io::Result<()> + Send + Sync>>,
}

enum Launch {
    Spawn,
    Capture,
    Exec,
}

struct CommandArgv<'a>(&'a Command);
impl core::fmt::Debug for CommandArgv<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut list = f.debug_list();
        list.entry(&self.0.argument_zero());
        for arg in &self.0.arguments { list.entry(arg); }
        list.finish()
    }
}
#[derive(Debug)]
struct CommandEnv<'a> {
    clear: bool,
    vars: &'a BTreeMap<OsString, Option<OsString>>,
}
impl core::fmt::Debug for Command {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if f.alternate() {
            let mut debug = f.debug_struct("Command");
            debug.field("program", &self.program).field("args", &CommandArgv(self));
            if self.clear_environment || !self.environment.is_empty() {
                debug.field("env", &CommandEnv { clear: self.clear_environment, vars: &self.environment });
            }
            if self.directory.is_some() { debug.field("cwd", &self.directory); }
            if self.stdin.is_some() { debug.field("stdin", &self.stdin); }
            if self.stdout.is_some() { debug.field("stdout", &self.stdout); }
            if self.stderr.is_some() { debug.field("stderr", &self.stderr); }
            #[cfg(target_os = "linux")]
            debug.field("create_pidfd", &false);
            return debug.finish();
        }
        if let Some(directory) = &self.directory { core::write!(f, "cd {directory:?} && ")?; }
        if self.clear_environment {
            f.write_str("env -i ")?;
        } else {
            let mut removed = false;
            for (key, value) in &self.environment {
                if value.is_none() {
                    if !removed { f.write_str("env ")?; removed = true; }
                    core::write!(f, "-u {} ", key.to_string_lossy())?;
                }
            }
        }
        for (key, value) in &self.environment {
            if let Some(value) = value { core::write!(f, "{}={value:?} ", key.to_string_lossy())?; }
        }
        if let Some(arg0) = &self.argument_zero {
            core::write!(f, "[{:?}] {arg0:?}", self.program)?;
        } else {
            core::fmt::Debug::fmt(&self.program, f)?;
        }
        for arg in &self.arguments { core::write!(f, " {arg:?}")?; }
        Ok(())
    }
}
impl Command {
    pub fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            argument_zero: None,
            arguments: Vec::new(),
            environment: BTreeMap::new(),
            clear_environment: false,
            directory: None,
            stdin: None,
            stdout: None,
            stderr: None,
            user_id: None,
            group_id: None,
            process_group: None,
            before_exec: Vec::new(),
        }
    }

    pub(crate) fn set_arg0(&mut self, arg: &OsStr) -> &mut Self {
        self.argument_zero = Some(arg.to_os_string());
        self
    }

    fn argument_zero(&self) -> &OsStr {
        self.argument_zero.as_deref().unwrap_or(self.program.as_os_str())
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self { self.arguments.push(arg.as_ref().to_os_string()); self }
    pub fn args<I, S>(&mut self, args: I) -> &mut Self where I: IntoIterator<Item = S>, S: AsRef<OsStr> { for arg in args { self.arg(arg); } self }
    pub fn env<K: AsRef<OsStr>, V: AsRef<OsStr>>(&mut self, key: K, value: V) -> &mut Self { self.environment.insert(key.as_ref().to_os_string(), Some(value.as_ref().to_os_string())); self }
    pub fn envs<I, K, V>(&mut self, values: I) -> &mut Self where I: IntoIterator<Item = (K, V)>, K: AsRef<OsStr>, V: AsRef<OsStr> { for (key, value) in values { self.env(key, value); } self }
    pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self { self.environment.insert(key.as_ref().to_os_string(), None); self }
    pub fn env_clear(&mut self) -> &mut Self { self.environment.clear(); self.clear_environment = true; self }
    pub fn current_dir<P: AsRef<Path>>(&mut self, path: P) -> &mut Self { self.directory = Some(path.as_ref().to_path_buf()); self }
    pub fn stdin<T: Into<Stdio>>(&mut self, stream: T) -> &mut Self { self.stdin = Some(stream.into()); self }
    pub fn stdout<T: Into<Stdio>>(&mut self, stream: T) -> &mut Self { self.stdout = Some(stream.into()); self }
    pub fn stderr<T: Into<Stdio>>(&mut self, stream: T) -> &mut Self { self.stderr = Some(stream.into()); self }
    pub fn get_program(&self) -> &OsStr { self.program.as_os_str() }
    /// The arguments after the program, in the order they were added.
    pub fn get_args(&self) -> CommandArgs<'_> { CommandArgs { inner: self.arguments.iter() } }
    /// The explicit environment changes, sorted by name: `None` marks a removal.
    pub fn get_envs(&self) -> CommandEnvs<'_> { CommandEnvs { inner: self.environment.iter() } }
    pub fn get_current_dir(&self) -> Option<&Path> { self.directory.as_deref() }
    pub fn spawn(&mut self) -> io::Result<Child> { self.spawn_inner(Launch::Spawn) }
    pub fn status(&mut self) -> io::Result<ExitStatus> { self.spawn()?.wait() }
    pub fn output(&mut self) -> io::Result<Output> { self.spawn_inner(Launch::Capture)?.wait_with_output() }

    pub(crate) fn set_uid(&mut self, uid: u32) -> &mut Self {
        self.user_id = Some(uid);
        self
    }

    pub(crate) fn set_gid(&mut self, gid: u32) -> &mut Self {
        self.group_id = Some(gid);
        self
    }

    pub(crate) fn set_process_group(&mut self, group: i32) -> &mut Self {
        self.process_group = Some(group);
        self
    }

    pub(crate) fn exec_current_process(&mut self) -> io::Error {
        self.spawn_inner(Launch::Exec).err().unwrap()
    }

    /// Registers a child-side hook. The caller must make it async-signal-safe.
    pub(crate) unsafe fn push_pre_exec<F>(&mut self, callback: F) -> &mut Self
    where F: FnMut() -> io::Result<()> + Send + Sync + 'static {
        self.before_exec.push(crate::boxed::Box::new(callback));
        self
    }

    fn fork_exec(&mut self, programs: &[CString], arguments: &[*mut c_char], environment: &[*mut c_char], cwd: Option<&CString>, streams: [&Option<File>; 3], search: bool, replace: bool) -> io::Result<i32> {
        // Prepare all owned buffers before fork. The child uses libc calls and
        // caller-supplied hooks, then execs or exits without running destructors.
        let mut shell_arguments = Vec::new();
        for program in programs {
            let mut argv = Vec::new();
            argv.push(c"/bin/sh".as_ptr() as *mut c_char);
            argv.push(program.as_ptr() as *mut c_char);
            argv.extend_from_slice(&arguments[1..]);
            shell_arguments.push(argv);
        }
        if replace {
            return Err(self.exec_prepared(programs, arguments, environment, cwd, streams, search, &shell_arguments));
        }
        let (mut read, write) = pipe_pair()?;
        // SAFETY: no Rust runtime operations are performed in the child except
        // the hooks whose caller guarantees async-signal-safety.
        let pid = unsafe { native::fork() };
        if pid < 0 { return Err(Error::last_os_error()); }
        if pid == 0 {
            let error = self.exec_prepared(programs, arguments, environment, cwd, streams, search, &shell_arguments);
            let code = error.raw_os_error().unwrap_or(22);
            let bytes = code.to_ne_bytes();
            let mut sent = 0;
            while sent < bytes.len() {
                // SAFETY: the pipe is live and this bounded buffer was created
                // on the stack. Its four-byte message is below PIPE_BUF.
                let count = unsafe { native::write(write.raw_fd(), bytes.as_ptr().add(sent) as *const c_void, bytes.len() - sent) };
                if count > 0 { sent += count as usize; }
                else if count < 0 && Error::last_os_error().raw_os_error() == Some(4) { continue; }
                else { break; }
            }
            // SAFETY: exit the fork child directly without Rust cleanup.
            unsafe { native::_exit(127) }
        }
        drop(write);
        let mut bytes = [0u8; 4];
        let mut received = 0;
        while received < bytes.len() {
            match read.read(&mut bytes[received..]) {
                Ok(0) if received == 0 => return Ok(pid),
                Ok(0) => break,
                Ok(count) => received += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => {
                    // SAFETY: on a broken handshake, terminate and reap our child.
                    unsafe { native::kill(pid, 9); }
                    let mut status = 0;
                    // SAFETY: pid is our unreaped child and status is writable.
                    unsafe { native::waitpid(pid, &mut status, 0); }
                    return Err(error);
                }
            }
        }
        let mut status = 0;
        // SAFETY: a reported setup/exec failure always exits the owned child.
        while unsafe { native::waitpid(pid, &mut status, 0) } < 0 {
            if Error::last_os_error().raw_os_error() != Some(4) { break; }
        }
        Err(Error::from_raw_os_error(if received == bytes.len() { i32::from_ne_bytes(bytes) } else { 5 }))
    }

    fn exec_prepared(
        &mut self,
        programs: &[CString],
        arguments: &[*mut c_char],
        environment: &[*mut c_char],
        cwd: Option<&CString>,
        streams: [&Option<File>; 3],
        search: bool,
        shell_arguments: &[Vec<*mut c_char>],
    ) -> io::Error {
        for (target, file) in streams.iter().enumerate() {
            if let Some(file) = file {
                // SAFETY: the source is open and target is a standard descriptor.
                if unsafe { native::dup2(file.raw_fd(), target as i32) } < 0 {
                    return Error::last_os_error();
                }
            }
        }
        if let Some(gid) = self.group_id {
            // SAFETY: setgid takes a value and validates the credentials.
            if unsafe { native::setgid(gid) } != 0 { return Error::last_os_error(); }
        }
        if let Some(uid) = self.user_id {
            // SAFETY: a zero count requires no group memory. Clear inherited
            // supplementary groups before changing the user when permitted.
            if unsafe { native::setgroups(0, core::ptr::null()) } != 0 {
                let error = Error::last_os_error();
                if error.raw_os_error() != Some(1) { return error; }
            }
            // SAFETY: setuid takes a value and validates the credentials.
            if unsafe { native::setuid(uid) } != 0 { return Error::last_os_error(); }
        }
        if let Some(cwd) = cwd {
            // SAFETY: this path is live and NUL-terminated.
            if unsafe { native::chdir(cwd.as_ptr()) } != 0 { return Error::last_os_error(); }
        }
        if let Some(group) = self.process_group {
            // SAFETY: zero selects the calling process. The OS validates group.
            if unsafe { native::setpgid(0, group) } != 0 { return Error::last_os_error(); }
        }
        // SAFETY: SIG_DFL is zero on supported Unix hosts.
        if unsafe { native::signal(13, 0) } == usize::MAX { return Error::last_os_error(); }
        for callback in &mut self.before_exec {
            if let Err(error) = callback() { return error; }
        }

        let mut denied = false;
        for (index, program) in programs.iter().enumerate() {
            // SAFETY: both pointer arrays terminate with a null and all
            // pointers remain backed by live NUL-terminated strings.
            unsafe { native::execve(program.as_ptr(), arguments.as_ptr(), environment.as_ptr()); }
            let error = Error::last_os_error();
            match error.raw_os_error() {
                Some(8) => {
                    // SAFETY: this argument list meets the same contract as argv.
                    unsafe { native::execve(c"/bin/sh".as_ptr(), shell_arguments[index].as_ptr(), environment.as_ptr()); }
                    return Error::last_os_error();
                }
                Some(13) if search => denied = true,
                Some(2 | 20) if search => {},
                _ => return error,
            }
        }
        Error::from_raw_os_error(if denied { 13 } else { 2 })
    }

    fn resolved_directory(&self) -> io::Result<PathBuf> {
        match &self.directory {
            Some(path) if path.is_absolute() => Ok(path.clone()),
            Some(path) => Ok(crate::env::current_dir()?.join(path)),
            None => crate::env::current_dir(),
        }
    }

    fn spawn_inner(&mut self, launch: Launch) -> io::Result<Child> {
        if self.program.as_encoded_bytes().is_empty() { return Err(Error::from_raw_os_error(2)); }
        let capture = matches!(launch, Launch::Capture);
        let replace = matches!(launch, Launch::Exec);
        let mut environment = BTreeMap::new();
        if !self.clear_environment { environment.extend(crate::env::vars_os()); }
        for (key, value) in &self.environment {
            match value { Some(value) => { environment.insert(key.clone(), value.clone()); }, None => { environment.remove(key); } }
        }
        let mut environment_strings = Vec::new();
        for (key, value) in &environment {
            let mut bytes = key.as_encoded_bytes().to_vec(); bytes.push(b'='); bytes.extend_from_slice(value.as_encoded_bytes());
            environment_strings.push(CString::new(bytes).map_err(|_| Error::from(ErrorKind::InvalidInput))?);
        }
        let mut environment_pointers: Vec<*mut c_char> = environment_strings.iter().map(|value| value.as_bytes_with_nul().as_ptr() as *mut c_char).collect(); environment_pointers.push(core::ptr::null_mut());
        let mut argument_strings = Vec::new(); argument_strings.push(c_string(self.argument_zero())?);
        for argument in &self.arguments { argument_strings.push(c_string(argument)?); }
        let mut argument_pointers: Vec<*mut c_char> = argument_strings.iter().map(|value| value.as_bytes_with_nul().as_ptr() as *mut c_char).collect(); argument_pointers.push(core::ptr::null_mut());
        let cwd = self.directory.as_deref().map(|path| c_string(path.as_os_str())).transpose()?;
        let (input, parent_input) = prepare_stream(self.stdin.as_ref(), capture, false)?;
        let (output, parent_output) = prepare_stream(self.stdout.as_ref(), capture, true)?;
        let (error, parent_error) = prepare_stream(self.stderr.as_ref(), capture, true)?;
        let mut paths = Vec::new();
        let search_path = !self.program.as_encoded_bytes().contains(&b'/');
        if !search_path {
            let path = Path::new(&self.program);
            paths.push((if path.is_absolute() { path.to_path_buf() } else { self.resolved_directory()?.join(path) }, path.to_path_buf()));
        } else {
            let search = environment.get(OsStr::new("PATH")).cloned().unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
            for path in search.as_encoded_bytes().split(|&byte| byte == b':') {
                let path = Path::new(OsStr::from_unix_bytes(path));
                let script = path.join(Path::new(&self.program));
                let executable = if script.is_absolute() { script.clone() } else { self.resolved_directory()?.join(&script) };
                paths.push((executable, script));
            }
        }
        if replace || !self.before_exec.is_empty() || self.user_id.is_some()
            || self.group_id.is_some() || self.process_group.is_some()
        {
            let programs: Vec<CString> = paths.iter().map(|(path, _)| c_string(path.as_os_str())).collect::<io::Result<_>>()?;
            let pid = self.fork_exec(&programs, &argument_pointers, &environment_pointers, cwd.as_ref(), [&input, &output, &error], search_path, replace)?;
            return Ok(Child { stdin: parent_input.map(ChildStdin::from_file), stdout: parent_output.map(|file| ChildStdout { file }), stderr: parent_error.map(|file| ChildStderr { file }), pid, status: None });
        }
        let mut actions = Actions::new()?;
        for (target, file) in [(0, &input), (1, &output), (2, &error)] {
            if let Some(file) = file { actions.duplicate(file.raw_fd(), target)?; }
            else {
                // SAFETY: F_GETFD queries only this process's descriptor table.
                if unsafe { native::fcntl(target, 1) } >= 0 { actions.inherit(target)?; }
            }
        }
        if let Some(cwd) = &cwd { actions.chdir(cwd)?; }
        let attributes = Attributes::new()?;
        let mut denied = false;
        for (path, script) in paths {
            let program = c_string(path.as_os_str())?;
            let mut pid = 0;
            // SAFETY: all opaque state was initialized by libc, each pointer
            // list is NUL-terminated, and all strings/FD owners outlive spawn.
            let mut code = unsafe { native::posix_spawn(&mut pid, program.as_bytes_with_nul().as_ptr() as *const c_char, &actions.0, &attributes.0, argument_pointers.as_ptr(), environment_pointers.as_ptr()) };
            #[cfg(target_os = "macos")]
            if code == 8 {
                // execvp's ENOEXEC fallback runs a readable script through sh.
                // Preserve all arguments after argv[0], including the trailing NUL.
                let script = c_string(script.as_os_str())?;
                let mut shell_arguments = Vec::new();
                shell_arguments.push(c"/bin/sh".as_ptr() as *mut c_char);
                shell_arguments.push(script.as_bytes_with_nul().as_ptr() as *mut c_char);
                shell_arguments.extend_from_slice(&argument_pointers[1..]);
                // SAFETY: both pointer arrays remain terminated and all backing
                // strings/action objects stay live for this synchronous spawn.
                code = unsafe { native::posix_spawn(&mut pid, c"/bin/sh".as_ptr(), &actions.0, &attributes.0, shell_arguments.as_ptr(), environment_pointers.as_ptr()) };
                if code != 0 { return Err(Error::from_raw_os_error(code)); }
            }
            if code == 0 { return Ok(Child { stdin: parent_input.map(ChildStdin::from_file), stdout: parent_output.map(|file| ChildStdout { file }), stderr: parent_error.map(|file| ChildStderr { file }), pid, status: None }); }
            if !search_path { return Err(Error::from_raw_os_error(code)); }
            if code == 13 { denied = true; } else if code != 2 && code != 20 { return Err(Error::from_raw_os_error(code)); }
        }
        Err(Error::from_raw_os_error(if denied { 13 } else { 2 }))
    }
}

fn normalize_file(file: File) -> io::Result<File> {
    duplicate_file(file.raw_fd())
}

fn duplicate_file(source: RawFd) -> io::Result<File> {
    // SAFETY: F_DUPFD_CLOEXEC atomically creates a distinct owned descriptor
    // above the standard streams, with close-on-exec set from its creation.
    let descriptor = unsafe { native::fcntl(source, native::DUPLICATE_CLOEXEC, 3i32) };
    if descriptor < 0 { Err(Error::last_os_error()) } else {
        // SAFETY: successful fcntl transferred a new unique descriptor to us.
        Ok(unsafe { File::from_raw_fd_unchecked(descriptor) })
    }
}
fn pipe_pair() -> io::Result<(File, File)> {
    let (read, write) = io::pipe_files()?;
    Ok((normalize_file(read)?, normalize_file(write)?))
}
fn prepare_stream(stream: Option<&Stdio>, capture: bool, output: bool) -> io::Result<(Option<File>, Option<File>)> {
    let default = if capture { if output { Stdio::piped() } else { Stdio::null() } } else { Stdio::inherit() };
    match &stream.unwrap_or(&default).stream {
        Stream::Inherit => Ok((None, None)),
        Stream::Null => Ok((Some(normalize_file(File::options().read(!output).write(output).open("/dev/null")?)?), None)),
        Stream::File(file) => Ok((Some(duplicate_file(file.raw_fd())?), None)),
        Stream::StandardFd(file) => Ok((Some(duplicate_file(*file)?), None)),
        Stream::Pipe => {
            let (read, write) = pipe_pair()?;
            if output { Ok((Some(write), Some(read))) } else {
                Ok((Some(read), Some(write)))
            }
        }
    }
}
struct Actions(native::SpawnActions);
impl Actions {
    fn new() -> io::Result<Self> {
        let mut value = native::empty_actions();
        // SAFETY: libc initializes an aligned native file-action object in this storage.
        unsafe { error_code(native::posix_spawn_file_actions_init(&mut value))?; }
        Ok(Self(value))
    }
    fn duplicate(&mut self, from: i32, to: i32) -> io::Result<()> {
        // SAFETY: this action object is initialized and from is an owned live FD.
        unsafe { error_code(native::posix_spawn_file_actions_adddup2(&mut self.0, from, to)) }
    }
    fn inherit(&mut self, descriptor: i32) -> io::Result<()> {
        // SAFETY: the caller checked that this inherited standard FD is open.
        unsafe {
            #[cfg(target_os = "macos")]
            { error_code(native::posix_spawn_file_actions_addinherit_np(&mut self.0, descriptor)) }
            // POSIX dup2(fd, fd) in spawn actions also clears FD_CLOEXEC.
            #[cfg(target_os = "linux")]
            { error_code(native::posix_spawn_file_actions_adddup2(&mut self.0, descriptor, descriptor)) }
        }
    }
    fn chdir(&mut self, directory: &CString) -> io::Result<()> {
        // SAFETY: the action object is initialized and directory retains its NUL.
        unsafe { error_code(native::posix_spawn_file_actions_addchdir_np(&mut self.0, directory.as_bytes_with_nul().as_ptr() as *const c_char)) }
    }
}
impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: this unique guard destroys its successfully initialized object.
        unsafe { native::posix_spawn_file_actions_destroy(&mut self.0); }
    }
}
struct Attributes(native::SpawnAttributes);
impl Attributes {
    fn new() -> io::Result<Self> {
        let mut value = native::empty_attributes();
        // SAFETY: libc initializes an aligned native spawn-attribute object here.
        unsafe { error_code(native::posix_spawnattr_init(&mut value))?; }
        let mut result = Self(value);
        #[cfg(target_os = "macos")]
        // SAFETY: the live attribute object receives Darwin's SIGPIPE bitset
        // and CLOEXEC_DEFAULT policy, retaining only explicit file actions.
        unsafe {
            let signals = 1u32 << 12;
            error_code(native::posix_spawnattr_setsigdefault(&mut result.0, &signals))?;
            error_code(native::posix_spawnattr_setflags(&mut result.0, 0x4000 | 0x0004))?;
        }
        #[cfg(target_os = "linux")]
        // SAFETY: libc receives its initialized sigset_t and attribute storage.
        // Reset inherited SIGPIPE disposition; owned file descriptors use CLOEXEC.
        unsafe {
            let signals = sigpipe_set()?;
            error_code(native::posix_spawnattr_setsigdefault(&mut result.0, &signals))?;
            error_code(native::posix_spawnattr_setflags(&mut result.0, 0x0004))?;
        }
        Ok(result)
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: this unique guard destroys its successfully initialized object.
        unsafe { native::posix_spawnattr_destroy(&mut self.0); }
    }
}

impl core::fmt::Debug for ChildStdin {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("ChildStdin").finish_non_exhaustive() }
}
impl core::fmt::Debug for ChildStdout {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("ChildStdout").finish_non_exhaustive() }
}
impl core::fmt::Debug for ChildStderr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("ChildStderr").finish_non_exhaustive() }
}
impl core::fmt::Debug for Child {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("Child").field("stdin", &self.stdin).field("stdout", &self.stdout).field("stderr", &self.stderr).finish_non_exhaustive() }
}
impl core::fmt::Debug for Stdio {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("Stdio").finish_non_exhaustive() }
}
