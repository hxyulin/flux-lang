use crate::clone::Clone;
use crate::ffi::c_void;
use crate::fmt::{self, Debug, Formatter};
use crate::marker::PhantomData;
use crate::ops::Drop;

#[cfg(target_arch = "aarch64")]
type VaListInner = *const c_void;

#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct VaListInner {
    gp_offset: u32,
    fp_offset: u32,
    overflow_arg_area: *const c_void,
    reg_save_area: *const c_void,
}

/// The C variable argument cursor for the current call.
#[repr(transparent)]
#[lang = "va_list"]
pub struct VaList<'a> {
    cursor: VaListInner,
    lifetime: PhantomData<&'a ()>,
}

impl Clone for VaList<'_> {
    fn clone(&self) -> Self {
        Self { cursor: self.cursor, lifetime: PhantomData }
    }
}

impl Debug for VaList<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("VaList").field(&self.cursor).finish()
    }
}

impl Drop for VaList<'_> {
    // C va_end has no machine action for these cursor representations.
    fn drop(&mut self) {}
}

pub(crate) trait VaArgSafe {}
impl VaArgSafe for i32 {}
impl VaArgSafe for u32 {}
impl VaArgSafe for i64 {}
impl VaArgSafe for u64 {}
impl VaArgSafe for isize {}
impl VaArgSafe for usize {}
impl VaArgSafe for f64 {}
impl<T> VaArgSafe for *const T {}
impl<T> VaArgSafe for *mut T {}

impl VaList<'_> {
    /// Reads and advances past the next C argument.
    ///
    /// # Safety
    /// A remaining argument must have the C representation of `T` after
    /// default argument promotion.
    pub unsafe fn next_arg<T: VaArgSafe>(&mut self) -> T {
        unsafe { va_arg(self) }
    }
}

#[lang = "va_start"]
#[rustc_intrinsic]
pub(crate) unsafe fn va_start<'a>(_scope: &'a mut ()) -> VaList<'a> {
    loop {}
}

#[rustc_intrinsic]
unsafe fn va_arg<T: VaArgSafe>(list: &mut VaList<'_>) -> T {
    loop {}
}
