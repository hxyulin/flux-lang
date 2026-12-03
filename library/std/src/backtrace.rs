//! Capturing and displaying the current OS thread's stack.

use crate::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};

/// Whether a backtrace holds frames.
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum BacktraceStatus {
    Unsupported,
    Disabled,
    Captured,
}

/// A captured OS thread stack backtrace.
pub struct Backtrace {
    inner: Inner,
}

enum Inner {
    Unsupported,
    Disabled,
    Captured(Vec<usize>),
}

impl Backtrace {
    fn enabled() -> bool {
        static ENABLED: AtomicU8 = AtomicU8::new(0);
        match ENABLED.load(Ordering::Relaxed) {
            0 => {}
            1 => return false,
            _ => return true,
        }
        let enabled = match crate::env::var("RUST_LIB_BACKTRACE") {
            Ok(value) => value != "0",
            Err(_) => match crate::env::var("RUST_BACKTRACE") {
                Ok(value) => value != "0",
                Err(_) => false,
            },
        };
        ENABLED.store(enabled as u8 + 1, Ordering::Relaxed);
        enabled
    }

    /// Capture the current stack when enabled through the environment.
    #[inline(never)]
    pub fn capture() -> Backtrace {
        if Backtrace::enabled() {
            Backtrace { inner: capture_frames() }
        } else {
            Backtrace::disabled()
        }
    }

    /// Capture the current stack regardless of the environment.
    #[inline(never)]
    pub fn force_capture() -> Backtrace {
        Backtrace { inner: capture_frames() }
    }

    /// Return a disabled backtrace without inspecting the stack.
    pub const fn disabled() -> Backtrace {
        Backtrace { inner: Inner::Disabled }
    }

    #[must_use]
    pub fn status(&self) -> BacktraceStatus {
        match self.inner {
            Inner::Unsupported => BacktraceStatus::Unsupported,
            Inner::Disabled => BacktraceStatus::Disabled,
            Inner::Captured(_) => BacktraceStatus::Captured,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native {
    use core::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub(super) struct SymbolInfo {
        pub image: *const c_char,
        pub base: *mut c_void,
        pub name: *const c_char,
        pub address: *mut c_void,
    }

    unsafe extern "C" {
        pub(super) fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
        pub(super) fn dladdr(address: *const c_void, info: *mut SymbolInfo) -> c_int;
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline(never)]
fn capture_frames() -> Inner {
    let mut frames = Vec::<usize>::new();
    let mut capacity = 32;
    loop {
        frames.resize(capacity, 0);
        // SAFETY: The buffer provides `capacity` writable pointer-sized slots.
        // The returned addresses are stored as integers and never dereferenced.
        let count = unsafe { native::backtrace(frames.as_mut_ptr().cast(), capacity as i32) };
        if count <= 0 {
            return Inner::Unsupported;
        }
        if count as usize != capacity || capacity == i32::MAX as usize {
            frames.truncate(count as usize);
            return Inner::Captured(frames);
        }
        capacity = (capacity * 2).min(i32::MAX as usize);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn capture_frames() -> Inner {
    Inner::Unsupported
}

struct Frame(usize);

impl Frame {
    fn write_name(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        unsafe {
            use core::ffi::CStr;
            use core::ptr::{null, null_mut};

            let mut info = native::SymbolInfo {
                image: null(),
                base: null_mut(),
                name: null(),
                address: null_mut(),
            };
            // Return addresses name the instruction after the call.
            let instruction = self.0.saturating_sub(1);
            // SAFETY: dladdr takes a numeric address and a writable C record.
            if native::dladdr(instruction as *const _, &mut info) != 0 && !info.name.is_null() {
                // SAFETY: On success dladdr provides a NUL-terminated symbol name.
                let name = crate::string::String::from_utf8_lossy(CStr::from_ptr(info.name).to_bytes());
                return f.write_str(&name);
            }
        }
        f.write_str("<unknown>")
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_name(f)
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{ fn: ")?;
        self.write_name(f)?;
        f.write_str(" }")
    }
}

impl fmt::Display for Backtrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Inner::Unsupported => f.write_str("unsupported backtrace"),
            Inner::Disabled => f.write_str("disabled backtrace"),
            Inner::Captured(frames) => {
                let start = if f.alternate() { 0 } else { frames.len().min(2) };
                for (index, &address) in frames[start..].iter().enumerate() {
                    if f.alternate() {
                        writeln!(f, "{index:4}: {address:#018x} - {}", Frame(address))?;
                    } else {
                        writeln!(f, "{index:4}: {}", Frame(address))?;
                    }
                }
                Ok(())
            }
        }
    }
}

impl fmt::Debug for Backtrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Inner::Unsupported => f.write_str("<unsupported>"),
            Inner::Disabled => f.write_str("<disabled>"),
            Inner::Captured(frames) => {
                f.write_str("Backtrace ")?;
                let mut list = f.debug_list();
                for &address in frames[frames.len().min(2)..].iter() {
                    list.entry(&Frame(address));
                }
                list.finish()
            }
        }
    }
}
