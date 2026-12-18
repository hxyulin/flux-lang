//! Comparing, searching and filling slices whose elements are their bytes.

use crate::cmp::Ordering;
use crate::intrinsics::{read_unaligned, size_of, write_bytes};
use crate::option::Option::{self, None, Some};
use crate::ptr;

unsafe extern "C" {
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
}

/// The identity of `T`, a constant once `T` is known. Lifetimes do not
/// matter: the types it is compared with have none.
#[rustc_intrinsic]
const fn type_id<T>() -> u128 {
    loop {}
}

// Always inline, like the two below: a program in several units leaves a call
// otherwise, and the code for both answers.
#[inline(always)]
pub(crate) const fn is_same<T, U>() -> bool {
    type_id::<T>() == type_id::<U>()
}

/// Whether `T` is an integer type, `bool` or `char`: its values are equal
/// when their bytes are, and cloning one copies them. This stands in for
/// rustc's specializations of slices' methods.
#[inline(always)]
pub const fn is_scalar<T>() -> bool {
    match size_of::<T>() {
        1 => is_same::<T, u8>() || is_same::<T, i8>() || is_same::<T, bool>(),
        2 => is_same::<T, u16>() || is_same::<T, i16>(),
        4 => is_same::<T, u32>() || is_same::<T, i32>() || is_same::<T, char>(),
        8 => {
            is_same::<T, u64>()
                || is_same::<T, i64>()
                || is_same::<T, usize>()
                || is_same::<T, isize>()
        }
        16 => is_same::<T, u128>() || is_same::<T, i128>(),
        _ => false,
    }
}

/// The bytes of a number, `bool` or `char` of 8 bytes at most, extended
/// with zeros.
///
/// # Safety
/// `T` must be one of these types.
#[inline]
unsafe fn scalar_bits<T>(value: &T) -> u64 {
    let value = value as *const T;
    // SAFETY: the caller's type has these many initialized, aligned bytes.
    unsafe {
        match size_of::<T>() {
            1 => *(value as *const u8) as u64,
            2 => *(value as *const u16) as u64,
            4 => *(value as *const u32) as u64,
            _ => *(value as *const u64),
        }
    }
}

/// Whether `value` is a number, `bool` or `char` whose bytes are all zero,
/// so that zeroed memory holds copies of it.
#[inline]
pub fn is_zero<T>(value: &T) -> bool {
    if !is_scalar::<T>() && !is_same::<T, f32>() && !is_same::<T, f64>() {
        return false;
    }
    if size_of::<T>() == 16 {
        // SAFETY: only `u128` and `i128` have 16 bytes.
        return unsafe { *(value as *const T as *const u128) } == 0;
    }
    // SAFETY: the types left have 8 bytes at most.
    unsafe { scalar_bits(value) == 0 }
}

/// Whether ordering `T` is ordering its one byte, unsigned.
#[inline(always)]
pub(crate) const fn is_unsigned_byte<T>() -> bool {
    is_same::<T, u8>() || is_same::<T, bool>()
}

/// Whether the `count` elements at `a` and at `b` have the same bytes.
///
/// # Safety
/// Both must be initialized elements of a type `is_scalar` accepts.
pub(crate) unsafe fn equal<T, U>(a: *const T, b: *const U, count: usize) -> bool {
    // SAFETY: the caller gives readable memory without padding.
    count == 0 || unsafe { memcmp(a as *const u8, b as *const u8, count * size_of::<T>()) } == 0
}

/// The order of two byte strings: by their first different byte, then by
/// their length.
#[inline(always)]
pub(crate) fn compare(a: &[u8], b: &[u8]) -> Ordering {
    let common = if a.len() < b.len() { a.len() } else { b.len() };
    // Short keys often differ at the first byte.
    if common != 0 && a[0] != b[0] {
        return a[0].cmp(&b[0]);
    }
    // SAFETY: both slices have `common` bytes.
    let order = if common <= 1 { 0 } else { unsafe { memcmp(a.as_ptr(), b.as_ptr(), common) } };
    if order != 0 { order.cmp(&0) } else { a.len().cmp(&b.len()) }
}

/// Whether `a` is before `b`, without a branch on the result: a sort could
/// not predict it.
pub(crate) fn is_less(a: &[u8], b: &[u8]) -> bool {
    let common = if a.len() < b.len() { a.len() } else { b.len() };
    // Most unrelated strings differ in the first word. Big-endian order
    // gives the first differing byte the greatest weight.
    // SAFETY: both slices contain the common prefix. The word loads need
    // no alignment and the remaining comparison stays within that prefix.
    let order = unsafe {
        let start = if common >= 8 {
            let x = u64::from_be(read_unaligned(a.as_ptr() as *const u64));
            let y = u64::from_be(read_unaligned(b.as_ptr() as *const u64));
            if x != y {
                return x < y;
            }
            8
        } else {
            0
        };
        if start == common {
            return a.len() < b.len();
        }
        memcmp(a.as_ptr().add(start), b.as_ptr().add(start), common - start)
    };
    (order < 0) | ((order == 0) & (a.len() < b.len()))
}

/// Sets `count` elements to `value`.
///
/// # Safety
/// `is_scalar` must accept `T`, and `dst` must be valid for `count` writes.
pub(crate) unsafe fn fill<T>(dst: *mut T, value: &T, count: usize) {
    if size_of::<T>() <= 8 {
        // SAFETY: a scalar of 8 bytes at most.
        let bits = unsafe { scalar_bits(value) };
        let first = bits as u8;
        if bits == (first as u64).wrapping_mul(LOW) >> (64 - 8 * size_of::<T>()) {
            // SAFETY: repeating `first` gives `value`'s bytes.
            unsafe { write_bytes(dst, first, count) };
            return;
        }
    }
    let mut i = 0;
    while i < count {
        // SAFETY: `i` is below `count`, and a scalar's copy is a clone.
        unsafe { ptr::write(dst.add(i), ptr::read(value)) };
        i += 1;
    }
}

/// Makes the `count` elements from `dst` on copies of `value` if it is a
/// number, `bool` or `char`, and returns whether it is.
///
/// # Safety
///
/// `dst` must be valid for writing `count` elements.
#[inline]
pub unsafe fn fill_scalar<T>(dst: *mut T, value: &T, count: usize) -> bool {
    if is_scalar::<T>() {
        // SAFETY: the caller gives room for the elements.
        unsafe { fill(dst, value, count) };
    }
    is_scalar::<T>()
}

const LOW: u64 = 0x0101_0101_0101_0101;
const HIGH: u64 = 0x8080_8080_8080_8080;

/// The high bit of each byte of `word` that is zero, exact for the lowest
/// such byte; above it, a byte of 1 may be marked as well.
const fn zero_bytes(word: u64) -> u64 {
    word.wrapping_sub(LOW) & !word & HIGH
}

/// Where `byte` first occurs in `bytes[start..end]`, which must be within
/// `bytes`.
pub(crate) fn find(byte: u8, bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    debug_assert!(start <= end && end <= bytes.len());
    let base = bytes.as_ptr();
    let repeated = byte as u64 * LOW;
    let mut at = start;
    while end - at >= 8 {
        // SAFETY: the eight bytes from `at` are below `end`.
        let word = u64::from_le(unsafe { read_unaligned(base.add(at) as *const u64) });
        let found = zero_bytes(word ^ repeated);
        if found != 0 {
            return Some(at + found.trailing_zeros() as usize / 8);
        }
        at += 8;
    }
    while at < end {
        // SAFETY: `at` is below `end`.
        if unsafe { *base.add(at) } == byte {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Where `byte` last occurs in `bytes[start..end]`, which must be within
/// `bytes`.
pub(crate) fn rfind(byte: u8, bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    debug_assert!(start <= end && end <= bytes.len());
    let base = bytes.as_ptr();
    let repeated = byte as u64 * LOW;
    let mut at = end;
    while at - start >= 8 {
        // SAFETY: the eight bytes before `at` are at or above `start`.
        let word = unsafe { read_unaligned(base.add(at - 8) as *const u64) };
        if zero_bytes(word ^ repeated) != 0 {
            break;
        }
        at -= 8;
    }
    while at > start {
        at -= 1;
        // SAFETY: `at` is at or above `start`.
        if unsafe { *base.add(at) } == byte {
            return Some(at);
        }
    }
    None
}
