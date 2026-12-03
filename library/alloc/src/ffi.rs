//! Owned NUL-terminated C strings with checked construction.

pub mod c_str {
    pub use super::{CString, FromVecWithNulError, IntoStringError, NulError};
}

use crate::borrow::{Borrow, Cow, ToOwned};
use crate::boxed::Box;
use crate::rc::Rc;
use crate::string::String;
use crate::sync::Arc;
use crate::vec::Vec;
use core::ffi::{CStr, c_char};
use core::hash::Hash;
use core::ops::Deref;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CString {
    inner: Box<[u8]>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NulError(usize, Vec<u8>);
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IntoStringError {
    inner: CString,
    error: core::str::Utf8Error,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FromVecWithNulError {
    error_kind: FromBytesWithNulErrorKind,
    bytes: Vec<u8>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
enum FromBytesWithNulErrorKind {
    InteriorNul(usize),
    NotNulTerminated,
}
impl CString {
    pub fn new<T: Into<Vec<u8>>>(value: T) -> Result<Self, NulError> {
        let mut bytes = value.into();
        if let Some(position) = bytes.iter().position(|&b| b == 0) {
            return Err(NulError(position, bytes));
        }
        bytes.push(0);
        Ok(Self {
            inner: bytes.into_boxed_slice(),
        })
    }
    /// The input must not contain a NUL byte; this appends the final terminator.
    pub unsafe fn from_vec_unchecked(mut bytes: Vec<u8>) -> Self {
        bytes.push(0);
        Self {
            inner: bytes.into_boxed_slice(),
        }
    }
    pub fn from_vec_with_nul(bytes: Vec<u8>) -> Result<Self, FromVecWithNulError> {
        match bytes.iter().position(|&b| b == 0) {
            Some(position) if position + 1 == bytes.len() => Ok(Self {
                inner: bytes.into_boxed_slice(),
            }),
            Some(position) => Err(FromVecWithNulError {
                bytes,
                error_kind: FromBytesWithNulErrorKind::InteriorNul(position),
            }),
            None => Err(FromVecWithNulError {
                bytes,
                error_kind: FromBytesWithNulErrorKind::NotNulTerminated,
            }),
        }
    }
    /// The input must contain exactly one NUL, at its final byte.
    pub unsafe fn from_vec_with_nul_unchecked(bytes: Vec<u8>) -> Self {
        Self {
            inner: bytes.into_boxed_slice(),
        }
    }
    pub fn as_c_str(&self) -> &CStr {
        // SAFETY: constructors establish a sole trailing NUL. CStr carries
        // the same length metadata as its backing byte slice, including NUL.
        unsafe { &*(&*self.inner as *const [u8] as *const CStr) }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.inner[..self.inner.len() - 1]
    }
    pub fn as_bytes_with_nul(&self) -> &[u8] {
        &self.inner
    }
    pub fn into_bytes(self) -> Vec<u8> {
        let mut bytes = self.into_inner().into_vec();
        bytes.pop();
        bytes
    }
    pub fn into_bytes_with_nul(self) -> Vec<u8> {
        self.into_inner().into_vec()
    }
    pub fn into_string(self) -> Result<String, IntoStringError> {
        match String::from_utf8(self.into_bytes()) {
            Ok(value) => Ok(value),
            Err(error) => {
                let utf8_error = error.utf8_error();
                // SAFETY: removing the final terminator retained the no-NUL
                // invariant even when the preceding bytes were invalid UTF-8.
                let inner = unsafe { Self::from_vec_unchecked(error.into_bytes()) };
                Err(IntoStringError {
                    inner,
                    error: utf8_error,
                })
            }
        }
    }
    pub fn into_boxed_c_str(self) -> Box<CStr> {
        // SAFETY: byte and CStr tails share layout and length metadata. The
        // allocation retains its single owner and its trailing NUL invariant.
        unsafe { Box::from_raw(Box::into_raw(self.into_inner()) as *mut CStr) }
    }
    pub fn into_raw(self) -> *mut c_char {
        Box::into_raw(self.into_inner()) as *mut u8 as *mut c_char
    }
    /// Reclaims a pointer returned by into_raw. Its allocation and terminator
    /// position must be unchanged and no other owner may reclaim it.
    pub unsafe fn from_raw(pointer: *mut c_char) -> Self {
        // SAFETY: the caller guarantees the original live CString allocation.
        let len = unsafe { CStr::from_ptr(pointer) }.to_bytes_with_nul().len();
        let pointer = core::ptr::slice_from_raw_parts_mut(pointer as *mut u8, len);
        // SAFETY: the scan recovered the original boxed-slice metadata.
        Self {
            inner: unsafe { Box::from_raw(pointer) },
        }
    }

    fn into_inner(self) -> Box<[u8]> {
        let owned = core::mem::ManuallyDrop::new(self);
        // SAFETY: The CString no longer drops, and the box is moved once.
        unsafe { core::ptr::read(&owned.inner) }
    }
}

impl Drop for CString {
    fn drop(&mut self) {
        // Constructors retain the trailing NUL, even for an empty string.
        self.inner[0] = 0;
    }
}
impl Default for CString {
    fn default() -> Self {
        Self::new(Vec::new()).unwrap()
    }
}
impl Deref for CString {
    type Target = CStr;
    fn deref(&self) -> &CStr {
        self.as_c_str()
    }
}
impl AsRef<CStr> for CString {
    fn as_ref(&self) -> &CStr {
        self.as_c_str()
    }
}
impl core::ops::Index<core::ops::RangeFull> for CString {
    type Output = CStr;

    fn index(&self, _: core::ops::RangeFull) -> &CStr { self.as_c_str() }
}

impl core::str::FromStr for CString {
    type Err = NulError;

    fn from_str(value: &str) -> Result<CString, NulError> { CString::new(value) }
}

impl From<Vec<core::num::NonZeroU8>> for CString {
    fn from(value: Vec<core::num::NonZeroU8>) -> CString {
        let (pointer, len, capacity) = value.into_raw_parts();
        // SAFETY: NonZeroU8 has the layout of u8, and every byte is nonzero.
        let bytes = unsafe { Vec::from_raw_parts(pointer.cast::<u8>(), len, capacity) };
        // SAFETY: The original vector's type excludes interior NUL bytes.
        unsafe { CString::from_vec_unchecked(bytes) }
    }
}

impl PartialEq<CStr> for CString {
    fn eq(&self, other: &CStr) -> bool { self.as_c_str() == other }
}

impl PartialEq<CString> for CStr {
    fn eq(&self, other: &CString) -> bool { self == other.as_c_str() }
}

impl PartialEq<&CStr> for CString {
    fn eq(&self, other: &&CStr) -> bool { self.as_c_str() == *other }
}

impl PartialEq<CString> for &CStr {
    fn eq(&self, other: &CString) -> bool { *self == other.as_c_str() }
}

impl PartialEq<Cow<'_, CStr>> for CStr {
    fn eq(&self, other: &Cow<'_, CStr>) -> bool { self == other.as_ref() }
}

impl PartialEq<Cow<'_, CStr>> for CString {
    fn eq(&self, other: &Cow<'_, CStr>) -> bool { self.as_c_str() == other.as_ref() }
}

impl PartialEq<CStr> for Cow<'_, CStr> {
    fn eq(&self, other: &CStr) -> bool { self.as_ref() == other }
}

impl PartialEq<&CStr> for Cow<'_, CStr> {
    fn eq(&self, other: &&CStr) -> bool { self.as_ref() == *other }
}

impl PartialEq<Cow<'_, CStr>> for &CStr {
    fn eq(&self, other: &Cow<'_, CStr>) -> bool { *self == other.as_ref() }
}

impl PartialEq<CString> for Cow<'_, CStr> {
    fn eq(&self, other: &CString) -> bool { self.as_ref() == other.as_c_str() }
}
impl Borrow<CStr> for CString {
    fn borrow(&self) -> &CStr {
        self.as_c_str()
    }
}
impl core::fmt::Debug for CString {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_c_str(), f)
    }
}
impl core::hash::Hash for CString {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state)
    }
}
impl From<&CStr> for CString {
    fn from(value: &CStr) -> Self {
        Self {
            inner: value.to_bytes_with_nul().into(),
        }
    }
}
impl From<CString> for Box<CStr> {
    fn from(value: CString) -> Self {
        value.into_boxed_c_str()
    }
}
impl From<Box<CStr>> for CString {
    fn from(value: Box<CStr>) -> Self {
        // SAFETY: the owned CStr tail has the same layout as its NUL-inclusive
        // byte slice. This transfers its allocation without duplicating it.
        Self {
            inner: unsafe { Box::from_raw(Box::into_raw(value) as *mut [u8]) },
        }
    }
}

impl From<CString> for Vec<u8> {
    fn from(value: CString) -> Self { value.into_bytes() }
}
impl From<&CStr> for Box<CStr> {
    fn from(value: &CStr) -> Self {
        CString::from(value).into_boxed_c_str()
    }
}

impl Clone for Box<CStr> {
    fn clone(&self) -> Self {
        Self::from(&**self)
    }
}

impl From<&mut CStr> for Box<CStr> {
    fn from(value: &mut CStr) -> Self { Self::from(&*value) }
}

impl From<Cow<'_, CStr>> for Box<CStr> {
    fn from(value: Cow<'_, CStr>) -> Self {
        match value {
            Cow::Borrowed(value) => Self::from(value),
            Cow::Owned(value) => value.into_boxed_c_str(),
        }
    }
}

impl Default for Box<CStr> {
    fn default() -> Self { Self::from(c"") }
}

macro_rules! shared_c_string {
    ($shared:ident) => {
        impl From<&CStr> for $shared<CStr> {
            fn from(value: &CStr) -> Self {
                let bytes: $shared<[u8]> = $shared::from(value.to_bytes_with_nul());
                // SAFETY: CStr has the layout of its NUL-inclusive byte slice.
                unsafe { $shared::from_raw($shared::into_raw(bytes) as *const CStr) }
            }
        }

        impl From<&mut CStr> for $shared<CStr> {
            fn from(value: &mut CStr) -> Self { Self::from(&*value) }
        }

        impl From<CString> for $shared<CStr> {
            fn from(value: CString) -> Self { Self::from(value.into_boxed_c_str()) }
        }

        impl Default for $shared<CStr> {
            fn default() -> Self { Self::from(c"") }
        }
    };
}
shared_c_string!(Rc);
shared_c_string!(Arc);
impl ToOwned for CStr {
    type Owned = CString;
    fn to_owned(&self) -> CString {
        CString::from(self)
    }
}
impl NulError {
    pub fn nul_position(&self) -> usize {
        self.0
    }
    pub fn into_vec(self) -> Vec<u8> {
        self.1
    }
}
impl core::fmt::Display for NulError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::write!(f, "nul byte found in provided data at position: {}", self.0)
    }
}
impl core::error::Error for NulError {}
impl IntoStringError {
    pub fn utf8_error(&self) -> core::str::Utf8Error {
        self.error
    }
    pub fn into_cstring(self) -> CString {
        self.inner
    }
}
impl core::fmt::Display for IntoStringError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::write!(f, "C string contained non-utf8 bytes")
    }
}
impl core::error::Error for IntoStringError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        Some(&self.error)
    }
}
impl FromVecWithNulError {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}
impl core::fmt::Display for FromVecWithNulError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.error_kind {
            FromBytesWithNulErrorKind::InteriorNul(position) => core::write!(
                f,
                "data provided contains an interior nul byte at pos {}",
                position
            ),
            FromBytesWithNulErrorKind::NotNulTerminated => {
                f.write_str("data provided is not nul terminated")
            }
        }
    }
}
impl core::error::Error for FromVecWithNulError {}

impl CStr {
    /// Its bytes as a string, with each invalid UTF-8 sequence replaced by U+FFFD.
    pub fn to_string_lossy(&self) -> crate::borrow::Cow<'_, str> { String::from_utf8_lossy(self.to_bytes()) }
    /// The boxed C string as an owned one.
    pub fn into_c_string(self: Box<CStr>) -> CString { CString::from(self) }
}

impl<'a> From<&'a CStr> for Cow<'a, CStr> {
    fn from(value: &'a CStr) -> Self { Cow::Borrowed(value) }
}
impl<'a> From<&'a CString> for Cow<'a, CStr> {
    fn from(value: &'a CString) -> Self { Cow::Borrowed(value.as_c_str()) }
}
impl From<CString> for Cow<'_, CStr> {
    fn from(value: CString) -> Self { Cow::Owned(value) }
}
impl From<Cow<'_, CStr>> for CString {
    fn from(value: Cow<'_, CStr>) -> Self { value.into_owned() }
}
