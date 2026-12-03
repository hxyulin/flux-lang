//! Compiler panic entry points. The runtime owns messages before invoking hooks
//! and either aborting or unwinding. Constant evaluation reports panics directly.

use crate::fmt::{Arguments, Debug, Display};
use crate::option::Option::{self, None, Some};
use crate::panic::{Location, PanicInfo};

unsafe extern "C" {
    fn abort() -> !;
}

/// The compilation's panic strategy, selected before runtime branches are built.
#[doc(hidden)]
#[rustc_intrinsic]
pub const fn __panic_unwind_enabled() -> bool { false }

/// Calls the callback and returns a caught exception pointer, or null on return.
/// Only the panic runtime may inspect and consume the returned exception.
///
/// # Safety
/// The callback must accept `data` and both must remain valid for the call.
/// A matching runtime must consume a returned exception pointer exactly once.
#[doc(hidden)]
#[rustc_intrinsic]
pub unsafe fn __panic_catch(callback: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) -> *mut u8 { loop {} }

unsafe extern "C-unwind" {
    fn __flux_panic_fmt(args: *const Arguments<'_>, location: *const Location<'static>) -> !;
}

#[unsafe(export_name = "__flux_dispatch_panic")]
pub(crate) unsafe extern "C-unwind" fn __default_panic_dispatch(info: *const PanicInfo<'_>) -> ! {
    // SAFETY: panic_fmt retains the arguments and their caller until dispatch returns or unwinds.
    unsafe {
        let info = &*info;
        __flux_panic_fmt(info.arguments(), info.caller())
    }
}

/// Prints the default panic message and an optional stack trace.
#[doc(hidden)]
pub fn __panic_print(
    args: Arguments<'_>,
    location: &Location<'_>,
    name: &str,
    trace: Option<Arguments<'_>>,
) {
    crate::io::print_panic(args, location, name, trace);
}

/// Panics with `message`.
#[lang = "panic"]
#[track_caller]
#[doc(hidden)]
#[rustc_do_not_const_check]
pub const fn panic(message: &'static str) -> ! {
    panic_fmt(Arguments::new_const(&[message]))
}

/// `panic!("{}", x)`.
#[lang = "panic_display"]
#[track_caller]
#[doc(hidden)]
#[rustc_do_not_const_check]
pub const fn panic_display<T: Display>(x: &T) -> ! {
    panic_fmt(format_args!("{}", *x))
}

/// `panic!` with a formatted message, owned by the panic runtime.
#[lang = "panic_fmt"]
#[track_caller]
#[doc(hidden)]
#[rustc_do_not_const_check]
pub const fn panic_fmt(args: Arguments<'_>) -> ! {
    let info = PanicInfo::new(&args, Location::caller());
    // SAFETY: the dispatcher only borrows this information while the arguments are live.
    unsafe { __default_panic_dispatch(&info) }
}

/// Reports invalid floating-point clamp bounds. Constant evaluation uses the
/// static message while the runtime also formats the supplied bounds.
#[lang = "panic_float_clamp"]
#[track_caller]
#[rustc_do_not_const_check]
pub(crate) const fn panic_float_clamp<T: Debug>(min: T, max: T) -> ! {
    panic!("min > max, or either was NaN. min = {min:?}, max = {max:?}")
}

/// `Option::expect` and `Result::expect` with message `msg`.
#[track_caller]
#[doc(hidden)]
pub const fn panic_str(msg: &str) -> ! {
    panic_display(&msg)
}

/// A failed bounds check: `a[i]` with `i` past the end.
#[lang = "panic_bounds_check"]
#[track_caller]
#[doc(hidden)]
pub fn panic_bounds_check(index: usize, len: usize) -> ! {
    panic_fmt(format_args!(
        "index out of bounds: the len is {} but the index is {}",
        len, index
    ))
}

/// The compiler's other checks, each a function as rustc's are.
macro_rules! panic_const {
    ($($name:ident $lang:literal = $message:literal,)*) => {
        $(
            #[lang = $lang]
            #[track_caller]
            #[doc(hidden)]
            pub fn $name() -> ! {
                panic_fmt(Arguments::new_const(&[$message]))
            }
        )*
    };
}

panic_const! {
    panic_const_add_overflow "panic_const_add_overflow" = "attempt to add with overflow",
    panic_const_sub_overflow "panic_const_sub_overflow" = "attempt to subtract with overflow",
    panic_const_mul_overflow "panic_const_mul_overflow" = "attempt to multiply with overflow",
    panic_const_div_overflow "panic_const_div_overflow" = "attempt to divide with overflow",
    panic_const_rem_overflow "panic_const_rem_overflow" = "attempt to calculate the remainder with overflow",
    panic_const_neg_overflow "panic_const_neg_overflow" = "attempt to negate with overflow",
    panic_const_shr_overflow "panic_const_shr_overflow" = "attempt to shift right with overflow",
    panic_const_shl_overflow "panic_const_shl_overflow" = "attempt to shift left with overflow",
    panic_const_div_by_zero "panic_const_div_by_zero" = "attempt to divide by zero",
    panic_const_rem_by_zero "panic_const_rem_by_zero" = "attempt to calculate the remainder with a divisor of zero",
}

/// Which assertion failed, for `assert_failed`.
#[doc(hidden)]
pub enum AssertKind {
    Eq,
    Ne,
    Match,
}

#[track_caller]
#[doc(hidden)]
pub fn assert_matches_failed<T: Debug + ?Sized>(
    value: &T,
    pattern: &str,
    args: Option<Arguments<'_>>,
) -> ! {
    struct Pattern<'a>(&'a str);

    impl Debug for Pattern<'_> {
        fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
            f.write_str(self.0)
        }
    }

    assert_failed(AssertKind::Match, value, &Pattern(pattern), args)
}

/// A failed `assert_eq!` or `assert_ne!`, whose operands must implement
/// `Debug`.
#[track_caller]
#[doc(hidden)]
pub fn assert_failed<T: Debug + ?Sized, U: Debug + ?Sized>(
    kind: AssertKind,
    left: &T,
    right: &U,
    args: Option<Arguments<'_>>,
) -> ! {
    // Format the references so the erased formatting arguments are sized.
    let left = &left;
    let right = &right;
    let op = match kind {
        AssertKind::Eq => "==",
        AssertKind::Ne => "!=",
        AssertKind::Match => "matches",
    };
    match args {
        Some(args) => panic_fmt(format_args!(
            "assertion `left {op} right` failed: {args}\n  left: {left:?}\n right: {right:?}"
        )),
        None => panic_fmt(format_args!(
            "assertion `left {op} right` failed\n  left: {left:?}\n right: {right:?}"
        )),
    }
}

/// `Result::unwrap` and friends' message, with the value they did not
/// expect.
#[track_caller]
#[doc(hidden)]
pub fn unwrap_failed<E: Debug>(msg: &str, error: &E) -> ! {
    panic_fmt(format_args!("{msg}: {error:?}"))
}

/// Terminates immediately, including when an ownership counter is exhausted.
#[doc(hidden)]
pub fn abort_now() -> ! {
    // SAFETY: C abort has no preconditions and never returns.
    unsafe { abort() }
}
