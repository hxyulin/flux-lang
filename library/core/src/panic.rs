//! Where panics happen.

use crate::any::Any;
use crate::fmt::{self, Arguments, Display, Formatter};
use crate::marker::Send;
use crate::option::Option::{self, Some};

/// Types whose owned values may cross an unwinding boundary.
#[lang = "unwind_safe"]
pub trait UnwindSafe {}

/// Types whose shared references may cross an unwinding boundary.
#[lang = "ref_unwind_safe"]
pub trait RefUnwindSafe {}

/// An explicit assertion that a value may cross an unwinding boundary.
#[derive(Clone, Copy, Debug, Default)]
pub struct AssertUnwindSafe<T>(pub T);

impl<T> From<T> for AssertUnwindSafe<T> {
    fn from(value: T) -> Self { Self(value) }
}

impl<T> UnwindSafe for AssertUnwindSafe<T> {}
impl<T> RefUnwindSafe for AssertUnwindSafe<T> {}

impl<T> crate::ops::Deref for AssertUnwindSafe<T> {
    type Target = T;
    fn deref(&self) -> &T { &self.0 }
}

impl<T> crate::ops::DerefMut for AssertUnwindSafe<T> {
    fn deref_mut(&mut self) -> &mut T { &mut self.0 }
}

impl<R, F: crate::ops::FnOnce() -> R> crate::ops::FnOnce<()> for AssertUnwindSafe<F> {
    type Output = R;
    fn call_once(self, _: ()) -> R { (self.0)() }
}

impl<F: crate::future::Future> crate::future::Future for AssertUnwindSafe<F> {
    type Output = F::Output;

    fn poll(
        self: crate::pin::Pin<&mut Self>,
        context: &mut crate::task::Context<'_>,
    ) -> crate::task::Poll<F::Output> {
        // SAFETY: the wrapper's pinned field stays in place for polling and
        // destruction; this projection never moves the future.
        unsafe { self.map_unchecked_mut(|wrapper| &mut wrapper.0) }.poll(context)
    }
}

/// A place in the source: a file, a line and a column, each counted
/// from one, as `#[track_caller]` functions get their caller's.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
#[lang = "Location"]
pub struct Location<'a> {
    file: &'a str,
    line: u32,
    col: u32,
}

impl<'a> Location<'a> {
    /// Where the function calling this was called, through
    /// `#[track_caller]` functions; where this is called otherwise.
    #[track_caller]
    pub const fn caller() -> &'static Location<'static> {
        crate::intrinsics::caller_location()
    }

    /// The file's path, as the compiler was given it.
    pub const fn file(&self) -> &'a str {
        self.file
    }

    /// The file name with a trailing NUL, for use with C APIs.
    pub const fn file_as_c_str(&self) -> &'a crate::ffi::CStr {
        // SAFETY: the compiler stores location file names as UTF-8 bytes
        // followed by one NUL, with no interior NUL.
        unsafe {
            let bytes = crate::slice::from_raw_parts(self.file.as_ptr(), self.file.len() + 1);
            crate::ffi::CStr::from_bytes_with_nul_unchecked(bytes)
        }
    }

    pub const fn line(&self) -> u32 {
        self.line
    }

    pub const fn column(&self) -> u32 {
        self.col
    }
}

/// `file:line:column`
impl Display for Location<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.file)?;
        f.write_str(":")?;
        Display::fmt(&self.line, f)?;
        f.write_str(":")?;
        Display::fmt(&self.col, f)
    }
}

/// The message and source location passed to a core panic handler.
#[lang = "panic_info"]
#[derive(Debug)]
pub struct PanicInfo<'a> {
    message: &'a Arguments<'a>,
    location: &'static Location<'static>,
}

impl<'a> PanicInfo<'a> {
    pub(crate) const fn new(message: &'a Arguments<'a>, location: &'static Location<'static>) -> Self {
        Self { message, location }
    }

    pub(crate) const fn arguments(&self) -> &Arguments<'_> { self.message }

    pub(crate) const fn caller(&self) -> &'static Location<'static> { self.location }

    pub fn message(&self) -> PanicMessage<'_> {
        PanicMessage { message: self.message }
    }

    pub fn location(&self) -> Option<&'static Location<'static>> {
        Some(self.location)
    }

    #[deprecated(note = "use message instead")]
    pub fn payload(&self) -> &(dyn Any + Send) {
        struct NoPayload;
        &NoPayload
    }
}

impl Display for PanicInfo<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("panicked at ")?;
        Display::fmt(self.location, f)?;
        f.write_str(":\n")?;
        f.write_fmt(*self.message)
    }
}

/// The arguments supplied to a panic, with formatting deferred.
pub struct PanicMessage<'a> {
    message: &'a Arguments<'a>,
}

impl PanicMessage<'_> {
    pub const fn as_str(&self) -> Option<&'static str> {
        self.message.as_str()
    }
}

impl Display for PanicMessage<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(*self.message)
    }
}

impl fmt::Debug for PanicMessage<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(self, f)
    }
}
