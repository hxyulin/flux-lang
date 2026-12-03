//! Types for calling C: its integer types on flux's targets (64-bit
//! Apple arm64 and Linux), and `CStr`.

use crate::clone::Clone;
use crate::cmp::Ordering;
use crate::cmp::{Eq, Ord, PartialEq, PartialOrd};
use crate::default::Default;
use crate::fmt::{self, Debug, Formatter};
use crate::intrinsics::{c_str_from_ptr, slice_from_raw_parts};
use crate::marker::Copy;
use crate::option::Option::{self, None, Some};
use crate::result::Result::{self, Err, Ok};

#[cfg(any(
    all(target_arch = "aarch64", target_vendor = "apple"),
    all(target_arch = "x86_64", target_os = "linux"),
))]
mod va_list;
#[cfg(any(
    all(target_arch = "aarch64", target_vendor = "apple"),
    all(target_arch = "x86_64", target_os = "linux"),
))]
pub use va_list::VaList;

/// A borrowed C string, NUL-terminated: what `c"..."` gives, as
/// `&'static CStr`. References carry a byte pointer and the length including
/// the terminating NUL. `as_ptr` returns only the byte pointer.
#[lang = "CStr"]
pub struct CStr {
    _unsized: (),
}

/// Why [`CStr::from_bytes_with_nul`] failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FromBytesWithNulError {
    /// A NUL before the last byte, at byte `position`.
    InteriorNul { position: usize },
    /// The last byte is not NUL.
    NotNulTerminated,
}

/// Why [`CStr::from_bytes_until_nul`] failed: there is no NUL.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FromBytesUntilNulError(());

pub mod c_str {
    pub use super::{CStr, FromBytesUntilNulError, FromBytesWithNulError};
}

impl fmt::Display for FromBytesWithNulError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InteriorNul { position } => crate::write!(f, "data provided contains an interior nul byte at byte position {position}"),
            Self::NotNulTerminated => f.write_str("data provided is not nul terminated"),
        }
    }
}
impl crate::error::Error for FromBytesWithNulError {}
impl fmt::Display for FromBytesUntilNulError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("data provided does not contain a nul")
    }
}
impl crate::error::Error for FromBytesUntilNulError {}

impl CStr {
    /// Borrows a readable NUL-terminated C string. The caller must ensure the
    /// terminator lies within a live allocation for the returned lifetime.
    pub const unsafe fn from_ptr<'a>(pointer: *const c_char) -> &'a CStr {
        // SAFETY: allocation validity and the terminating NUL are required by
        // the caller. The helper scans bytes and retains their length.
        unsafe { c_str_from_ptr(pointer as *const u8) }
    }
    /// The C string `bytes` is, which must end in its only NUL.
    pub const fn from_bytes_with_nul(bytes: &[u8]) -> Result<&CStr, FromBytesWithNulError> {
        match nul_position(bytes) {
            Some(position) if position + 1 == bytes.len() => {
                // SAFETY: the scan established a sole trailing NUL.
                Ok(unsafe { Self::from_bytes_with_nul_unchecked(bytes) })
            }
            Some(position) => Err(FromBytesWithNulError::InteriorNul { position }),
            None => Err(FromBytesWithNulError::NotNulTerminated),
        }
    }

    /// The C string at the start of `bytes`, up to its first NUL.
    pub const fn from_bytes_until_nul(bytes: &[u8]) -> Result<&CStr, FromBytesUntilNulError> {
        match nul_position(bytes) {
            Some(position) => {
                // SAFETY: the first NUL lies within bytes. The prefix includes
                // that terminator and contains no earlier NUL.
                let prefix = unsafe { slice_from_raw_parts(bytes.as_ptr(), position + 1) };
                Ok(unsafe { Self::from_bytes_with_nul_unchecked(prefix) })
            }
            None => Err(FromBytesUntilNulError(())),
        }
    }

    /// A pointer to its first byte, valid while the borrow lasts.
    #[inline(always)]
    pub const fn as_ptr(&self) -> *const c_char {
        self as *const CStr as *const c_char
    }

    /// The C string `bytes` is, without checking it.
    ///
    /// # Safety
    /// `bytes` must end in a NUL and contain no other NUL.
    pub const unsafe fn from_bytes_with_nul_unchecked(bytes: &[u8]) -> &CStr {
        // SAFETY: a CStr reference has a byte slice's pointer and length
        // (with the NUL), and the caller guarantees a sole trailing NUL.
        unsafe { &*(bytes as *const [u8] as *const CStr) }
    }

    /// Its length in bytes, without the NUL.
    pub const fn count_bytes(&self) -> usize {
        self.to_bytes_with_nul().len() - 1
    }

    /// Whether it has no bytes before the NUL.
    pub const fn is_empty(&self) -> bool {
        self.count_bytes() == 0
    }

    /// Its bytes, without the NUL.
    pub const fn to_bytes(&self) -> &[u8] {
        match self.to_bytes_with_nul() {
            [bytes @ .., _] => bytes,
            [] => &[],
        }
    }

    /// Its bytes, with the NUL.
    pub const fn to_bytes_with_nul(&self) -> &[u8] {
        // SAFETY: a CStr uses a byte slice's layout including the trailing NUL.
        unsafe { &*(self as *const CStr as *const [u8]) }
    }

    /// Its bytes as a `str`, if they are UTF-8.
    pub const fn to_str(&self) -> Result<&str, crate::str::Utf8Error> {
        crate::str::from_utf8(self.to_bytes())
    }
}

/// Where the first NUL in `bytes` is, if there is one.
const fn nul_position(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0 {
            return Some(i);
        }
        i += 1;
    }
    None
}

impl AsRef<CStr> for CStr {
    fn as_ref(&self) -> &CStr { self }
}

impl crate::ops::Index<crate::ops::RangeFrom<usize>> for CStr {
    type Output = CStr;

    #[track_caller]
    fn index(&self, index: crate::ops::RangeFrom<usize>) -> &CStr {
        let bytes = self.to_bytes_with_nul();
        assert!(index.start < bytes.len(), "index out of bounds: the len is {} but the index is {}", bytes.len(), index.start);
        // SAFETY: The nonempty suffix retains the only NUL at the end.
        unsafe { CStr::from_bytes_with_nul_unchecked(&bytes[index.start..]) }
    }
}

impl crate::ops::Index<crate::range::RangeFrom<usize>> for CStr {
    type Output = CStr;

    #[track_caller]
    fn index(&self, index: crate::range::RangeFrom<usize>) -> &CStr {
        &self[crate::ops::RangeFrom::from(index)]
    }
}

/// Byte by byte, as rustc's derived impl compares their bytes.
impl PartialEq for CStr {
    fn eq(&self, other: &CStr) -> bool {
        self.to_bytes() == other.to_bytes()
    }
}

impl Eq for CStr {}

impl PartialEq<&CStr> for CStr {
    fn eq(&self, other: &&CStr) -> bool {
        PartialEq::eq(self, *other)
    }
}

impl PartialOrd for CStr {
    fn partial_cmp(&self, other: &CStr) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Byte by byte, as rustc's compares their bytes.
impl Ord for CStr {
    fn cmp(&self, other: &CStr) -> Ordering {
        let (a, b) = (self.to_bytes(), other.to_bytes());
        let mut i = 0;
        while i < a.len() && i < b.len() {
            if a[i] != b[i] {
                return if a[i] < b[i] { Ordering::Less } else { Ordering::Greater };
            }
            i += 1;
        }
        a.len().cmp(&b.len())
    }
}

impl Default for &CStr {
    fn default() -> Self {
        c""
    }
}

/// Its bytes in quotes, as rustc's (a `ByteStr`'s): ASCII escaped as
/// `u8::escape_ascii` does, other characters as `char::escape_debug`,
/// and bytes that are not UTF-8 as `\xNN`.
impl Debug for CStr {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("\"")?;
        let bytes = self.to_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                fmt::escape_ascii(b, f)?;
                i += 1;
                continue;
            }
            match utf8_char(bytes, i) {
                Some((c, len)) => {
                    match fmt::escape_debug(c, true, true) {
                        Some(escape) => escape.write(f)?,
                        None => fmt::Write::write_char(f, c)?,
                    }
                    i += len;
                }
                None => {
                    fmt::escape_ascii(b, f)?;
                    i += 1;
                }
            }
        }
        f.write_str("\"")
    }
}

/// The `char` whose UTF-8 bytes start at `bytes[i]`, and how many there
/// are, if they are UTF-8.
fn utf8_char(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    let b = bytes[i] as u32;
    let (len, init, min) = if b >= 0xC2 && b < 0xE0 {
        (2, b & 0x1F, 0x80)
    } else if b >= 0xE0 && b < 0xF0 {
        (3, b & 0x0F, 0x800)
    } else if b >= 0xF0 && b < 0xF5 {
        (4, b & 0x07, 0x10000)
    } else {
        return None;
    };
    if i + len > bytes.len() {
        return None;
    }
    let mut c = init;
    let mut k = 1;
    while k < len {
        let next = bytes[i + k] as u32;
        if next & 0xC0 != 0x80 {
            return None;
        }
        c = (c << 6) | (next & 0x3F);
        k += 1;
    }
    if c < min || c > 0x10FFFF || (c >= 0xD800 && c <= 0xDFFF) {
        return None;
    }
    Some((unsafe { crate::char::from_u32_unchecked(c) }, len))
}

/// C's opaque void type. Its byte representation follows Rust's inhabited
/// enum; its implementation variants are unavailable outside trusted core.
#[lang = "c_void"]
#[repr(u8)]
pub enum c_void {
    #[doc(hidden)]
    __variant1,
    #[doc(hidden)]
    __variant2,
}
impl Debug for c_void {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result { f.debug_struct("c_void").finish() }
}

pub type c_char = i8;
pub type c_schar = i8;
pub type c_uchar = u8;
pub type c_short = i16;
pub type c_ushort = u16;
pub type c_int = i32;
pub type c_uint = u32;
pub type c_long = i64;
pub type c_ulong = u64;
pub type c_longlong = i64;
pub type c_ulonglong = u64;
pub type c_float = f32;
pub type c_double = f64;

impl crate::hash::Hash for CStr {
    fn hash<H: crate::hash::Hasher>(&self, state: &mut H) {
        crate::hash::Hash::hash(self.to_bytes(), state);
    }
}
