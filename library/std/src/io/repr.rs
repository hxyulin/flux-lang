//! What an `io::Error` holds, in one word as in rustc's library.
//!
//! Every fallible I/O call returns an `io::Result`, and nearly all succeed.
//! With one word for the error, the result stays in registers.
use core::marker::PhantomData;
use core::ptr::NonNull;

use super::ErrorKind;
use crate::alloc_crate::boxed::Box;

pub(super) type Payload = Box<dyn core::error::Error + Send + Sync>;

/// An error of the library's own, without a payload.
pub(crate) struct Message { pub(crate) kind: ErrorKind, pub(crate) text: &'static str }

pub(super) struct Custom { pub(super) kind: ErrorKind, pub(super) error: Payload }

/// What the word stands for. `C` is how the caller gets at a custom error.
pub(super) enum Data<C> {
    Os(i32),
    Simple(ErrorKind),
    Message(&'static Message),
    Custom(C),
}

/// The low two bits tell the variants of `Data` apart: addresses of a
/// `Message` or a `Custom` are multiples of 8. The high half holds an error
/// code or a kind. No tag and value together are zero.
pub(super) struct Repr(NonNull<()>, PhantomData<Data<Box<Custom>>>);

const TAG: usize = 0b11;
const MESSAGE: usize = 0b00;
const CUSTOM: usize = 0b01;
const OS: usize = 0b10;
const SIMPLE: usize = 0b11;

// SAFETY: a `Data<Box<Custom>>` is both, and that is what the word stands for.
unsafe impl Send for Repr {}
unsafe impl Sync for Repr {}

impl Repr {
    pub(super) const fn message(message: &'static Message) -> Self {
        // SAFETY: the address of a reference is not null.
        Self(unsafe { NonNull::new_unchecked(message as *const Message as *mut ()) }, PhantomData)
    }

    pub(super) fn custom(custom: Box<Custom>) -> Self {
        let address = Box::into_raw(custom) as *mut u8;
        // SAFETY: the tag goes into the low bits that alignment leaves zero, so
        // the sum is not null and stays in the block.
        Self(unsafe { NonNull::new_unchecked(address.add(CUSTOM) as *mut ()) }, PhantomData)
    }

    #[inline]
    pub(super) fn os(code: i32) -> Self { Self::pack(code as u32, OS) }

    #[inline]
    pub(super) fn simple(kind: ErrorKind) -> Self { Self::pack(kind as u32, SIMPLE) }

    #[inline]
    fn pack(value: u32, tag: usize) -> Self {
        // SAFETY: neither tag used here is zero.
        Self(unsafe { NonNull::new_unchecked(((value as usize) << 32 | tag) as *mut ()) }, PhantomData)
    }

    fn unpack(&self) -> Data<*mut Custom> {
        let word = self.0.as_ptr();
        let high = (word as usize >> 32) as u32;
        match word as usize & TAG {
            OS => Data::Os(high as i32),
            // SAFETY: the value was a kind in `simple`.
            SIMPLE => Data::Simple(unsafe { core::mem::transmute::<u8, ErrorKind>(high as u8) }),
            // SAFETY: undoes `custom`.
            CUSTOM => Data::Custom(unsafe { (word as *mut u8).sub(CUSTOM) as *mut Custom }),
            // SAFETY: `message` made the word from a reference.
            _ => Data::Message(unsafe { &*(word as *const Message) }),
        }
    }

    pub(super) fn data(&self) -> Data<&Custom> {
        match self.unpack() {
            Data::Os(code) => Data::Os(code),
            Data::Simple(kind) => Data::Simple(kind),
            Data::Message(message) => Data::Message(message),
            // SAFETY: the word owns the box, and is borrowed.
            Data::Custom(custom) => Data::Custom(unsafe { &*custom }),
        }
    }

    pub(super) fn custom_mut(&mut self) -> Option<&mut Custom> {
        match self.unpack() {
            // SAFETY: the word owns the box, and is borrowed exclusively.
            Data::Custom(custom) => Some(unsafe { &mut *custom }),
            _ => None,
        }
    }

    /// The custom error, or the word back if it stands for something else.
    pub(super) fn into_custom(self) -> core::result::Result<Box<Custom>, Self> {
        match self.unpack() {
            Data::Custom(custom) => {
                core::mem::forget(self);
                // SAFETY: the box came from `Box::into_raw`, and the word that
                // owned it is gone.
                Ok(unsafe { Box::from_raw(custom) })
            }
            _ => Err(self),
        }
    }
}

impl Drop for Repr {
    #[inline]
    fn drop(&mut self) {
        #[cold]
        #[inline(never)]
        fn free(custom: *mut Custom) {
            // SAFETY: as in `into_custom`.
            drop(unsafe { Box::from_raw(custom) });
        }
        if self.0.as_ptr() as usize & TAG == CUSTOM
            && let Data::Custom(custom) = self.unpack()
        {
            free(custom);
        }
    }
}
