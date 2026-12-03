//! Native operations shared across socket address families.
use crate::fs::File;
use crate::io::{Error, ErrorKind, Result};
use crate::os::fd::{AsRawFd, FromRawFd};
use crate::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const CLOEXEC: i32 = 0o2000000;
#[cfg(target_os = "macos")]
const CLOEXEC: i32 = 0;
#[cfg(target_os = "linux")]
pub(super) const NO_SIGNAL: i32 = 0x4000;
#[cfg(target_os = "macos")]
pub(super) const NO_SIGNAL: i32 = 0x80000;
pub(super) const PEEK: i32 = 2;
#[cfg(target_os = "macos")]
pub(super) const SOL_SOCKET: i32 = 0xffff;
#[cfg(target_os = "linux")]
pub(super) const SOL_SOCKET: i32 = 1;

#[cfg(target_os = "macos")]
pub(super) const RECEIVE_TIMEOUT: i32 = 0x1006;
#[cfg(target_os = "linux")]
pub(super) const RECEIVE_TIMEOUT: i32 = 20;
#[cfg(target_os = "macos")]
pub(super) const SEND_TIMEOUT: i32 = 0x1005;
#[cfg(target_os = "linux")]
pub(super) const SEND_TIMEOUT: i32 = 21;
#[cfg(target_os = "macos")]
pub(super) const IN_PROGRESS: i32 = 36;
#[cfg(target_os = "linux")]
pub(super) const IN_PROGRESS: i32 = 115;

#[cfg(target_os = "macos")]
type PollCount = u32;
#[cfg(target_os = "linux")]
type PollCount = usize;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn socketpair(domain: i32, kind: i32, protocol: i32, fds: *mut i32) -> i32;
    pub(super) fn bind(fd: i32, addr: *const u8, len: u32) -> i32;
    pub(super) fn connect(fd: i32, addr: *const u8, len: u32) -> i32;
    pub(super) fn listen(fd: i32, backlog: i32) -> i32;
    pub(super) fn getsockname(fd: i32, addr: *mut u8, len: *mut u32) -> i32;
    pub(super) fn getpeername(fd: i32, addr: *mut u8, len: *mut u32) -> i32;
    fn getsockopt(
        fd: i32,
        level: i32,
        option: i32,
        value: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn setsockopt(fd: i32, level: i32, option: i32, value: *const u8, len: u32) -> i32;
    #[cfg(target_os = "macos")]
    fn accept(fd: i32, addr: *mut u8, len: *mut u32) -> i32;
    #[cfg(target_os = "linux")]
    fn accept4(fd: i32, addr: *mut u8, len: *mut u32, flags: i32) -> i32;
    pub(super) fn send(fd: i32, buf: *const u8, len: usize, flags: i32) -> isize;
    pub(super) fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    pub(super) fn sendto(
        fd: i32,
        buf: *const u8,
        len: usize,
        flags: i32,
        addr: *const u8,
        addrlen: u32,
    ) -> isize;
    pub(super) fn recvfrom(
        fd: i32,
        buf: *mut u8,
        len: usize,
        flags: i32,
        addr: *mut u8,
        addrlen: *mut u32,
    ) -> isize;
    fn shutdown(fd: i32, how: i32) -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn poll(fds: *mut PollFd, count: PollCount, timeout_ms: i32) -> i32;
}

pub(super) fn status(code: i32) -> Result<()> {
    if code < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn byte_count(count: isize) -> Result<usize> {
    if count < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(count as usize)
    }
}

pub(super) fn get_option<const N: usize>(fd: i32, level: i32, option: i32) -> Result<[u8; N]> {
    let mut value = [0; N];
    let mut len = N as u32;
    // SAFETY: value has len writable bytes and len is initialized.
    status(unsafe { getsockopt(fd, level, option, value.as_mut_ptr(), &mut len) })?;
    if len != N as u32 {
        return Err(Error::from(crate::io::ErrorKind::InvalidData));
    }
    Ok(value)
}

pub(super) fn set_option(fd: i32, level: i32, option: i32, value: &[u8]) -> Result<()> {
    // SAFETY: value has the initialized bytes passed to the kernel.
    status(unsafe { setsockopt(fd, level, option, value.as_ptr(), value.len() as u32) })
}

pub(super) fn get_int_option(fd: i32, level: i32, option: i32) -> Result<i32> {
    Ok(i32::from_ne_bytes(get_option(fd, level, option)?))
}

pub(super) fn set_int_option(fd: i32, level: i32, option: i32, value: i32) -> Result<()> {
    set_option(fd, level, option, &value.to_ne_bytes())
}

pub(super) fn take_error(fd: i32) -> Result<Option<Error>> {
    #[cfg(target_os = "macos")]
    const SO_ERROR: i32 = 0x1007;
    #[cfg(target_os = "linux")]
    const SO_ERROR: i32 = 4;
    let code = get_int_option(fd, SOL_SOCKET, SO_ERROR)?;
    Ok((code != 0).then(|| Error::from_raw_os_error(code)))
}

pub(super) fn zero_timeout() -> Error {
    Error::new(ErrorKind::InvalidInput, "cannot set a 0 duration timeout")
}

pub(super) fn set_timeout(fd: i32, option: i32, duration: Option<Duration>) -> Result<()> {
    let (seconds, micros) = match duration {
        Some(duration) => {
            if duration.is_zero() {
                return Err(zero_timeout());
            }
            let seconds = duration.as_secs().min(i64::MAX as u64) as i64;
            let micros = duration.subsec_micros().max(u32::from(seconds == 0));
            (seconds, micros)
        }
        None => (0, 0),
    };
    let mut value = [0u8; 16];
    value[..8].copy_from_slice(&seconds.to_ne_bytes());
    // timeval uses a 32-bit microseconds field and trailing padding on
    // Darwin. On Linux x86-64 both fields are 64 bits.
    #[cfg(target_os = "macos")]
    value[8..12].copy_from_slice(&(micros as i32).to_ne_bytes());
    #[cfg(target_os = "linux")]
    value[8..16].copy_from_slice(&(micros as i64).to_ne_bytes());
    set_option(fd, SOL_SOCKET, option, &value)
}

pub(super) fn timeout(fd: i32, option: i32) -> Result<Option<Duration>> {
    let value = get_option::<16>(fd, SOL_SOCKET, option)?;
    let seconds = i64::from_ne_bytes(value[..8].try_into().unwrap()) as u64;
    #[cfg(target_os = "macos")]
    let micros = i32::from_ne_bytes(value[8..12].try_into().unwrap()) as u32;
    #[cfg(target_os = "linux")]
    let micros = i64::from_ne_bytes(value[8..16].try_into().unwrap()) as u32;
    Ok((seconds != 0 || micros != 0).then(|| Duration::new(seconds, micros * 1000)))
}

pub(super) fn wait_for_connect(fd: i32, timeout: Duration) -> Result<()> {
    const WRITABLE: i16 = 4; // POLLOUT on both Unix targets.
    let start = Instant::now();
    let mut socket = PollFd { fd, events: WRITABLE, revents: 0 };
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(Error::new(ErrorKind::TimedOut, "connection timed out"));
        }
        let millis = (timeout - elapsed).as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: socket is a live, writable pollfd with a borrowed descriptor.
        let ready = unsafe { poll(&mut socket, 1, millis) };
        if ready > 0 {
            if let Some(error) = take_error(fd)? {
                return Err(error);
            }
            if socket.revents & WRITABLE != 0 {
                return Ok(());
            }
            return Err(Error::other("no error set after POLLHUP"));
        }
        if ready < 0 {
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

pub(super) fn shutdown_socket(fd: i32, how: super::Shutdown) -> Result<()> {
    let how = match how {
        super::Shutdown::Read => 0,
        super::Shutdown::Write => 1,
        super::Shutdown::Both => 2,
    };
    // SAFETY: the caller's socket stays live and how is a native selector.
    status(unsafe { shutdown(fd, how) })
}

fn finish(file: File) -> Result<File> {
    #[cfg(target_os = "macos")]
    // SAFETY: this is a new live descriptor. F_SETFD takes an integer flag.
    status(unsafe { fcntl(file.as_raw_fd(), 2, 1i32) })?;
    Ok(file)
}

pub(super) fn socket_file(domain: i32, kind: i32) -> Result<File> {
    // SAFETY: a successful socket call transfers a new descriptor.
    let fd = unsafe { socket(domain, kind | CLOEXEC, 0) };
    status(fd)?;
    // SAFETY: this is the unique owner of the successful descriptor.
    finish(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn socket_pair(domain: i32, kind: i32) -> Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: fds has two writable slots for the newly owned descriptors.
    status(unsafe { socketpair(domain, kind | CLOEXEC, 0, fds.as_mut_ptr()) })?;
    // SAFETY: successful socketpair returned two distinct owned descriptors.
    let (a, b) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    Ok((finish(a)?, finish(b)?))
}

/// Accepts a socket, writing its address within the caller's output storage.
///
/// # Safety
/// The caller must provide a live listener and a writable buffer of *len bytes.
pub(super) unsafe fn accept_file(fd: i32, addr: *mut u8, len: *mut u32) -> Result<File> {
    loop {
        // SAFETY: the caller keeps the address and length live and writable.
        #[cfg(target_os = "macos")]
        let accepted = unsafe { accept(fd, addr, len) };
        #[cfg(target_os = "linux")]
        let accepted = unsafe { accept4(fd, addr, len, CLOEXEC) };
        if accepted >= 0 {
            // SAFETY: successful accept transferred a new owned descriptor.
            return finish(unsafe { File::from_raw_fd(accepted) });
        }
        let error = Error::last_os_error();
        if error.kind() != crate::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub(super) fn set_nonblocking(fd: i32, nonblocking: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    const NONBLOCK: i32 = 0x4;
    #[cfg(target_os = "linux")]
    const NONBLOCK: i32 = 0o4000;
    // SAFETY: F_GETFL reads flags and takes no trailing argument.
    let flags = unsafe { fcntl(fd, 3) };
    status(flags)?;
    let flags = if nonblocking {
        flags | NONBLOCK
    } else {
        flags & !NONBLOCK
    };
    // SAFETY: F_SETFL takes an integer containing the updated flags.
    status(unsafe { fcntl(fd, 4, flags) })
}
