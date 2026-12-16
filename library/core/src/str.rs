//! `str`'s methods, its iterators and UTF-8 validation.
//!
//! A `str` is UTF-8 bytes behind a pointer with a length, as a `[u8]`
//! is, so a `&str` and a `&[u8]` convert by casting the pointer, as
//! Rust's `core` does; a part of a string (`&s[1..3]`, `split_at`,
//! `trim`) is a part of its bytes, checked to start and end at
//! characters.

use crate::clone::Clone;
use crate::cmp::Ordering::{self, Equal, Greater, Less};
use crate::cmp::{Eq, Ord, PartialEq, PartialOrd};
use crate::iter::{DoubleEndedIterator, ExactSizeIterator, Iterator};
use crate::marker::Copy;
use crate::ops::{Bound, FnMut, Index, IndexMut, Range, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};
use crate::option::Option::{self, None, Some};
use crate::panicking::panic;
use crate::result::Result::{self, Err, Ok};
use crate::slice::{bytes, SliceIndex};

mod search;
#[doc(hidden)]
pub use self::search::State as SearchState;

/// The `str` the bytes are, if they are UTF-8.
pub const fn from_utf8(v: &[u8]) -> Result<&str, Utf8Error> {
    match validate_utf8(v) {
        Ok(()) => Ok(unsafe { from_utf8_unchecked(v) }),
        Err(e) => Err(e),
    }
}

/// Views the bytes as mutable text after validating their UTF-8 encoding.
pub const fn from_utf8_mut(v: &mut [u8]) -> Result<&mut str, Utf8Error> {
    match validate_utf8(v) {
        // SAFETY: the validator checked the entire slice.
        Ok(()) => Ok(unsafe { from_utf8_unchecked_mut(v) }),
        Err(e) => Err(e),
    }
}

/// The `str` the bytes are, which must be UTF-8.
pub const unsafe fn from_utf8_unchecked(v: &[u8]) -> &str {
    unsafe { &*(v as *const [u8] as *const str) }
}

/// The mutable `str` the bytes are, which must be UTF-8.
pub const unsafe fn from_utf8_unchecked_mut(v: &mut [u8]) -> &mut str {
    unsafe { &mut *(v as *mut [u8] as *mut str) }
}

/// Why bytes are not UTF-8: where the valid prefix ends, and how long
/// the invalid sequence after it is (`None` if the input ended inside
/// a character).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Utf8Error {
    valid_up_to: usize,
    /// 0 for `None`.
    error_len: u8,
}

/// As rustc's derived impl writes it, with `error_len` an `Option`.
impl crate::fmt::Debug for Utf8Error {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("Utf8Error")
            .field("valid_up_to", &self.valid_up_to)
            .field("error_len", &self.error_len())
            .finish()
    }
}

impl crate::fmt::Display for Utf8Error {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        match self.error_len() {
            Some(len) => write!(
                f,
                "invalid utf-8 sequence of {} bytes from index {}",
                len, self.valid_up_to
            ),
            None => write!(f, "incomplete utf-8 byte sequence from index {}", self.valid_up_to),
        }
    }
}

impl Utf8Error {
    /// How many bytes from the start are valid UTF-8.
    pub const fn valid_up_to(&self) -> usize {
        self.valid_up_to
    }

    /// How many bytes after the valid ones are invalid, or `None` if the
    /// input ended in the middle of a character.
    pub const fn error_len(&self) -> Option<usize> {
        if self.error_len == 0 { None } else { Some(self.error_len as usize) }
    }
}

impl [u8] {
    /// Iterates over valid UTF-8 spans and the invalid sequences between them.
    pub fn utf8_chunks(&self) -> Utf8Chunks<'_> {
        Utf8Chunks { source: self }
    }
}

/// A valid UTF-8 span and the invalid sequence that follows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utf8Chunk<'a> {
    valid: &'a str,
    invalid: &'a [u8],
}

impl<'a> Utf8Chunk<'a> {
    pub fn valid(&self) -> &'a str { self.valid }
    pub fn invalid(&self) -> &'a [u8] { self.invalid }
}

/// Iterates over a byte slice's successive UTF-8 chunks.
#[derive(Clone)]
pub struct Utf8Chunks<'a> {
    source: &'a [u8],
}

impl<'a> Iterator for Utf8Chunks<'a> {
    type Item = Utf8Chunk<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let source = self.source;
        if source.is_empty() { return None; }
        let chunk = match from_utf8(source) {
            Ok(valid) => {
                self.source = &[];
                Utf8Chunk { valid, invalid: &[] }
            }
            Err(error) => {
                let (valid, invalid_and_rest) = source.split_at(error.valid_up_to());
                let (invalid, rest) = invalid_and_rest.split_at(
                    error.error_len().unwrap_or(invalid_and_rest.len()),
                );
                self.source = rest;
                // SAFETY: validation guarantees that the prefix is UTF-8.
                Utf8Chunk { valid: unsafe { from_utf8_unchecked(valid) }, invalid }
            }
        };
        Some(chunk)
    }
}

impl crate::iter::FusedIterator for Utf8Chunks<'_> {}

impl crate::fmt::Debug for Utf8Chunks<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("Utf8Chunks").field("source", &Utf8ChunkSource(self.source)).finish()
    }
}

struct Utf8ChunkSource<'a>(&'a [u8]);

impl crate::fmt::Debug for Utf8ChunkSource<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        use crate::fmt::Write;
        f.write_char('"')?;
        for chunk in self.0.utf8_chunks() {
            for c in chunk.valid().chars() {
                if let Some(escape) = crate::fmt::escape_debug(c, true, false) {
                    escape.write(f)?;
                } else {
                    f.write_char(c)?;
                }
            }
            for &byte in chunk.invalid() {
                write!(f, "\\x{:02X}", byte)?;
            }
        }
        f.write_char('"')
    }
}

/// How many bytes a character starting with `first` takes: 0 if no
/// character starts with it.
const fn utf8_char_width(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    }
}

/// Whether `byte` continues a character: `0b10xx_xxxx`.
const fn is_continuation(byte: u8) -> bool {
    (byte as i8) < -64
}

/// Checks that `v` is UTF-8, as Rust's `run_utf8_validation` does.
const fn validate_utf8(v: &[u8]) -> Result<(), Utf8Error> {
    let len = v.len();
    let mut index = 0;
    while index < len {
        let start = index;
        let first = v[index];
        if first >= 128 {
            let width = utf8_char_width(first);
            if width == 0 {
                return Err(Utf8Error { valid_up_to: start, error_len: 1 });
            }
            if index + 1 >= len {
                return Err(Utf8Error { valid_up_to: start, error_len: 0 });
            }
            let second = v[index + 1];
            let valid = match width {
                2 => is_continuation(second),
                3 => match (first, second) {
                    (0xE0, 0xA0..=0xBF)
                    | (0xE1..=0xEC, 0x80..=0xBF)
                    | (0xED, 0x80..=0x9F)
                    | (0xEE..=0xEF, 0x80..=0xBF) => true,
                    _ => false,
                },
                _ => match (first, second) {
                    (0xF0, 0x90..=0xBF) | (0xF1..=0xF3, 0x80..=0xBF) | (0xF4, 0x80..=0x8F) => true,
                    _ => false,
                },
            };
            if !valid {
                return Err(Utf8Error { valid_up_to: start, error_len: 1 });
            }
            index += 1;
            let mut seen = 2;
            while seen < width {
                if index + 1 >= len {
                    return Err(Utf8Error { valid_up_to: start, error_len: 0 });
                }
                if !is_continuation(v[index + 1]) {
                    return Err(Utf8Error { valid_up_to: start, error_len: seen as u8 });
                }
                index += 1;
                seen += 1;
            }
        }
        index += 1;
    }
    Ok(())
}

/// The character that starts at `v[at]`, valid UTF-8, and its width.
#[inline]
const fn decode_at(v: &[u8], at: usize) -> (char, usize) {
    let first = v[at];
    if first < 0x80 { (first as char, 1) } else { decode_wide(v, at) }
}

/// [`decode_at`] for a character past ASCII.
#[inline(never)]
const fn decode_wide(v: &[u8], at: usize) -> (char, usize) {
    let first = v[at] as u32;
    let (code, width) = if first < 0xE0 {
        (((first & 0x1F) << 6) | (v[at + 1] as u32 & 0x3F), 2)
    } else if first < 0xF0 {
        let code = ((first & 0x0F) << 12)
            | ((v[at + 1] as u32 & 0x3F) << 6)
            | (v[at + 2] as u32 & 0x3F);
        (code, 3)
    } else {
        let code = ((first & 0x07) << 18)
            | ((v[at + 1] as u32 & 0x3F) << 12)
            | ((v[at + 2] as u32 & 0x3F) << 6)
            | (v[at + 3] as u32 & 0x3F);
        (code, 4)
    };
    (unsafe { char::from_u32_unchecked(code) }, width)
}

/// Whether the `needle.len()` bytes of `haystack` from `at` on are
/// `needle`'s, if there are as many.
fn bytes_at(haystack: &[u8], at: usize, needle: &[u8]) -> bool {
    at <= haystack.len()
        && haystack.len() - at >= needle.len()
        // SAFETY: both have as many bytes as `needle`.
        && unsafe { bytes::equal(haystack.as_ptr().add(at), needle.as_ptr(), needle.len()) }
}

/// `c`'s UTF-8 bytes, in the first `c.len_utf8()` of the array.
pub(crate) const fn encode_utf8(c: char) -> [u8; 4] {
    let code = c as u32;
    if code < 0x80 {
        [code as u8, 0, 0, 0]
    } else if code < 0x800 {
        [0xC0 | (code >> 6) as u8, 0x80 | (code & 0x3F) as u8, 0, 0]
    } else if code < 0x10000 {
        [
            0xE0 | (code >> 12) as u8,
            0x80 | ((code >> 6) & 0x3F) as u8,
            0x80 | (code & 0x3F) as u8,
            0,
        ]
    } else {
        [
            0xF0 | (code >> 18) as u8,
            0x80 | ((code >> 12) & 0x3F) as u8,
            0x80 | ((code >> 6) & 0x3F) as u8,
            0x80 | (code & 0x3F) as u8,
        ]
    }
}

/// What `find`, `split`, `trim_matches` and the other searching
/// methods look for: a `&str`, a `char`, an array or slice of `char`s
/// (any of them), or a closure `FnMut(char) -> bool` (the characters it
/// is `true` for). Rust's `Pattern` is unstable; programs only use its
/// implementations. A pattern is searched for between two byte offsets
/// at character boundaries, from either end.
pub trait Pattern: Sized {
    /// The first match within `haystack[lo..hi]`: its start and end.
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)>;
    /// The last match within `haystack[lo..hi]`.
    fn next_match_back_in(&mut self, haystack: &str, lo: usize, hi: usize)
    -> Option<(usize, usize)>;
    /// How long the match `haystack` starts with is, if it starts with
    /// one.
    fn prefix_len(&mut self, haystack: &str) -> Option<usize>;
    /// How long the match `haystack` ends with is, if it ends with one.
    fn suffix_len(&mut self, haystack: &str) -> Option<usize>;
    /// Prints what rustc's `Searcher` for the pattern prints.
    #[doc(hidden)]
    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result;
}

/// A pattern of single characters, whose matches are the same searched
/// for from either end: rustc's `DoubleEndedSearcher`, which
/// `trim_matches` and the back ends of `split` and `matches` need.
pub trait CharPattern: Pattern {}

/// The character that ends at `v[end]` (exclusive), valid UTF-8, and
/// where it starts.
fn decode_before(v: &[u8], end: usize) -> (char, usize) {
    let mut start = end - 1;
    while is_continuation(v[start]) {
        start -= 1;
    }
    (decode_at(v, start).0, start)
}

impl Pattern for &str {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        search::find(haystack, self, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        search::rfind(haystack, self, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        if bytes_at(haystack.as_bytes(), 0, self.as_bytes()) { Some(self.len()) } else { None }
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        let (h, n) = (haystack.as_bytes(), self.as_bytes());
        if n.len() <= h.len() && bytes_at(h, h.len() - n.len(), n) {
            Some(n.len())
        } else {
            None
        }
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_str(self, f)
    }
}

impl Pattern for &&str {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        search::find(haystack, *self, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        search::rfind(haystack, *self, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        let mut s: &str = *self;
        s.prefix_len(haystack)
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        let mut s: &str = *self;
        s.suffix_len(haystack)
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_str(self, f)
    }
}

impl Pattern for char {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        if self.is_ascii() {
            let at = bytes::find(*self as u8, haystack.as_bytes(), lo, hi)?;
            return Some((at, at + 1));
        }
        let bytes = encode_utf8(*self);
        let needle = unsafe { from_utf8_unchecked(&bytes[..self.len_utf8()]) };
        search::find(haystack, needle, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        if self.is_ascii() {
            let at = bytes::rfind(*self as u8, haystack.as_bytes(), lo, hi)?;
            return Some((at, at + 1));
        }
        let bytes = encode_utf8(*self);
        let needle = unsafe { from_utf8_unchecked(&bytes[..self.len_utf8()]) };
        search::rfind(haystack, needle, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        match haystack.chars().next() {
            Some(c) if c == *self => Some(c.len_utf8()),
            _ => None,
        }
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        match haystack.chars().next_back() {
            Some(c) if c == *self => Some(c.len_utf8()),
            _ => None,
        }
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_char(*self, f)
    }
}

impl CharPattern for char {}

/// Whether `c` is one of `set`.
fn char_in(set: &[char], c: char) -> bool {
    let mut i = 0;
    while i < set.len() {
        if set[i] == c {
            return true;
        }
        i += 1;
    }
    false
}

/// What a pattern of characters (a closure, or a set of characters)
/// says of one character.
trait CharEq {
    fn matches(&mut self, c: char) -> bool;
}

impl<F: FnMut(char) -> bool> CharEq for F {
    fn matches(&mut self, c: char) -> bool {
        self(c)
    }
}

/// `[char; N]` and the others, as a set.
struct CharSet<'a> {
    set: &'a [char],
}

impl CharEq for CharSet<'_> {
    fn matches(&mut self, c: char) -> bool {
        char_in(self.set, c)
    }
}

/// The first character within `haystack[lo..hi]` that `eq` matches.
fn char_eq_next<E: CharEq>(eq: &mut E, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let v = haystack.as_bytes();
    let mut at = lo;
    while at < hi {
        let (c, width) = decode_at(v, at);
        if eq.matches(c) {
            return Some((at, at + width));
        }
        at += width;
    }
    None
}

/// The last character within `haystack[lo..hi]` that `eq` matches.
fn char_eq_next_back<E: CharEq>(
    eq: &mut E,
    haystack: &str,
    lo: usize,
    hi: usize,
) -> Option<(usize, usize)> {
    let v = haystack.as_bytes();
    let mut end = hi;
    while end > lo {
        let (c, start) = decode_before(v, end);
        if eq.matches(c) {
            return Some((start, end));
        }
        end = start;
    }
    None
}

/// The length of the character `haystack` starts with, if `eq` matches
/// it.
fn char_eq_prefix<E: CharEq>(eq: &mut E, haystack: &str) -> Option<usize> {
    match haystack.chars().next() {
        Some(c) if eq.matches(c) => Some(c.len_utf8()),
        _ => None,
    }
}

/// The length of the character `haystack` ends with, if `eq` matches it.
fn char_eq_suffix<E: CharEq>(eq: &mut E, haystack: &str) -> Option<usize> {
    match haystack.chars().next_back() {
        Some(c) if eq.matches(c) => Some(c.len_utf8()),
        _ => None,
    }
}

impl<F: FnMut(char) -> bool> Pattern for F {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        char_eq_next(self, haystack, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        char_eq_next_back(self, haystack, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_prefix(self, haystack)
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_suffix(self, haystack)
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_predicate(f)
    }
}

impl<F: FnMut(char) -> bool> CharPattern for F {}

impl<const N: usize> Pattern for [char; N] {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        char_eq_next(&mut CharSet { set: self }, haystack, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        char_eq_next_back(&mut CharSet { set: self }, haystack, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_prefix(&mut CharSet { set: self }, haystack)
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_suffix(&mut CharSet { set: self }, haystack)
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_set("CharArraySearcher", self, f)
    }
}

impl<const N: usize> CharPattern for [char; N] {}

impl<const N: usize> Pattern for &[char; N] {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        char_eq_next(&mut CharSet { set: *self }, haystack, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        char_eq_next_back(&mut CharSet { set: *self }, haystack, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_prefix(&mut CharSet { set: *self }, haystack)
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_suffix(&mut CharSet { set: *self }, haystack)
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_set("CharArrayRefSearcher", *self, f)
    }
}

impl<const N: usize> CharPattern for &[char; N] {}

impl Pattern for &[char] {
    fn next_match_in(&mut self, haystack: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
        char_eq_next(&mut CharSet { set: *self }, haystack, lo, hi)
    }

    fn next_match_back_in(
        &mut self,
        haystack: &str,
        lo: usize,
        hi: usize,
    ) -> Option<(usize, usize)> {
        char_eq_next_back(&mut CharSet { set: *self }, haystack, lo, hi)
    }

    fn prefix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_prefix(&mut CharSet { set: *self }, haystack)
    }

    fn suffix_len(&mut self, haystack: &str) -> Option<usize> {
        char_eq_suffix(&mut CharSet { set: *self }, haystack)
    }

    fn fmt_searcher(&self, state: &SearchState<'_>, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        state.fmt_set("CharSliceSearcher", *self, f)
    }
}

impl CharPattern for &[char] {}

impl str {
    /// The `str` the bytes are, if they are UTF-8.
    pub const fn from_utf8(v: &[u8]) -> Result<&str, Utf8Error> {
        from_utf8(v)
    }

    /// Borrows mutable bytes as a string after validating UTF-8.
    pub const fn from_utf8_mut(v: &mut [u8]) -> Result<&mut str, Utf8Error> {
        from_utf8_mut(v)
    }

    /// The `str` the bytes are, which must be UTF-8.
    pub const unsafe fn from_utf8_unchecked(v: &[u8]) -> &str {
        unsafe { from_utf8_unchecked(v) }
    }

    /// Borrows mutable bytes as a string without validating UTF-8.
    /// # Safety
    /// The bytes must already contain valid UTF-8.
    pub const unsafe fn from_utf8_unchecked_mut(v: &mut [u8]) -> &mut str {
        // SAFETY: the caller guarantees UTF-8 validity.
        unsafe { from_utf8_unchecked_mut(v) }
    }

    /// The length in bytes.
    pub const fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Whether the string has no bytes.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The string's UTF-8 bytes.
    pub const fn as_bytes(&self) -> &[u8] {
        unsafe { &*(self as *const str as *const [u8]) }
    }

    /// A pointer to the first byte, for C: valid while the string is.
    pub const fn as_ptr(&self) -> *const u8 {
        self as *const str as *const u8
    }

    /// A mutable pointer to the first UTF-8 byte, without accessing it.
    pub const fn as_mut_ptr(&mut self) -> *mut u8 { self as *mut str as *mut u8 }

    /// # Safety
    /// The bytes must contain valid UTF-8 before this borrow ends.
    pub const unsafe fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: slice and string pointers share their data and length layout;
        // the caller preserves UTF-8 validity before reusing the string.
        unsafe { &mut *(self as *mut str as *mut [u8]) }
    }

    /// Changes only ASCII letters, preserving all UTF-8 code units.
    pub const fn make_ascii_uppercase(&mut self) {
        // SAFETY: ASCII case conversion preserves UTF-8 validity.
        unsafe { self.as_bytes_mut().make_ascii_uppercase(); }
    }
    /// Changes only ASCII letters, preserving all UTF-8 code units.
    pub const fn make_ascii_lowercase(&mut self) {
        // SAFETY: ASCII case conversion preserves UTF-8 validity.
        unsafe { self.as_bytes_mut().make_ascii_lowercase(); }
    }

    /// Whether `index` is the start or end of a character: 0, the
    /// length, or a byte that is not a continuation.
    pub const fn is_char_boundary(&self, index: usize) -> bool {
        if index == 0 {
            return true;
        }
        let bytes = self.as_bytes();
        if index >= bytes.len() {
            return index == bytes.len();
        }
        !is_continuation(bytes[index])
    }

    /// Finds the last character boundary at or before the requested byte.
    pub const fn floor_char_boundary(&self, index: usize) -> usize {
        let len = self.len();
        let mut index = if index > len { len } else { index };
        while !self.is_char_boundary(index) {
            index -= 1;
        }
        index
    }

    /// Finds the first character boundary at or after the requested byte.
    pub const fn ceil_char_boundary(&self, index: usize) -> usize {
        let len = self.len();
        let mut index = if index > len { len } else { index };
        while !self.is_char_boundary(index) {
            index += 1;
        }
        index
    }

    /// Whether every byte is ASCII.
    pub const fn is_ascii(&self) -> bool {
        self.as_bytes().is_ascii()
    }

    /// Whether the strings are equal ignoring ASCII case.
    pub const fn eq_ignore_ascii_case(&self, other: &str) -> bool {
        self.as_bytes().eq_ignore_ascii_case(other.as_bytes())
    }

    /// An iterator over the bytes.
    pub fn bytes(&self) -> Bytes<'_> {
        Bytes {
            bytes: self.as_bytes(),
            front: 0,
            back: self.len(),
        }
    }

    /// An iterator over the characters, decoded from UTF-8.
    pub fn chars(&self) -> Chars<'_> {
        Chars {
            bytes: self.as_bytes(),
            front: 0,
            back: self.len(),
        }
    }

    /// An iterator over the characters and the byte offsets they start
    /// at.
    pub fn char_indices(&self) -> CharIndices<'_> {
        CharIndices { chars: self.chars() }
    }

    /// Whether the string starts with a match of `pat`.
    pub fn starts_with<P: Pattern>(&self, mut pat: P) -> bool {
        pat.prefix_len(self).is_some()
    }

    /// Whether the string ends with a match of `pat`.
    pub fn ends_with<P: Pattern>(&self, mut pat: P) -> bool {
        pat.suffix_len(self).is_some()
    }

    /// Whether `pat` occurs in the string.
    pub fn contains<P: Pattern>(&self, mut pat: P) -> bool {
        pat.next_match_in(self, 0, self.len()).is_some()
    }

    /// The byte offset where `pat` first occurs.
    pub fn find<P: Pattern>(&self, mut pat: P) -> Option<usize> {
        match pat.next_match_in(self, 0, self.len()) {
            Some((start, _)) => Some(start),
            None => None,
        }
    }

    /// The byte offset where `pat` last occurs.
    pub fn rfind<P: Pattern>(&self, mut pat: P) -> Option<usize> {
        match pat.next_match_back_in(self, 0, self.len()) {
            Some((start, _)) => Some(start),
            None => None,
        }
    }

    /// The string without a match of `prefix` at its start, if it starts
    /// with one.
    pub fn strip_prefix<P: Pattern>(&self, mut prefix: P) -> Option<&str> {
        match prefix.prefix_len(self) {
            Some(n) => Some(substr(self, n, self.len())),
            None => None,
        }
    }

    /// The string without a match of `suffix` at its end, if it ends
    /// with one.
    pub fn strip_suffix<P: Pattern>(&self, mut suffix: P) -> Option<&str> {
        match suffix.suffix_len(self) {
            Some(n) => Some(substr(self, 0, self.len() - n)),
            None => None,
        }
    }

    /// Removes a matching prefix and suffix, if both are present and disjoint.
    pub fn strip_circumfix<P: Pattern, S: Pattern>(&self, prefix: P, suffix: S) -> Option<&str> {
        self.strip_prefix(prefix)?.strip_suffix(suffix)
    }

    /// Removes a matching prefix, or returns the original string.
    pub fn trim_prefix<P: Pattern>(&self, prefix: P) -> &str {
        self.strip_prefix(prefix).unwrap_or(self)
    }

    /// Removes a matching suffix, or returns the original string.
    pub fn trim_suffix<P: Pattern>(&self, suffix: P) -> &str {
        self.strip_suffix(suffix).unwrap_or(self)
    }

    /// The parts before and after the first match of `delimiter`.
    pub fn split_once<P: Pattern>(&self, mut delimiter: P) -> Option<(&str, &str)> {
        let (start, end) = delimiter.next_match_in(self, 0, self.len())?;
        Some((substr(self, 0, start), substr(self, end, self.len())))
    }

    /// The parts before and after the last match of `delimiter`.
    pub fn rsplit_once<P: Pattern>(&self, mut delimiter: P) -> Option<(&str, &str)> {
        let (start, end) = delimiter.next_match_back_in(self, 0, self.len())?;
        Some((substr(self, 0, start), substr(self, end, self.len())))
    }

    /// The string without the characters `pat` matches at either end.
    pub fn trim_matches<P: CharPattern>(&self, mut pat: P) -> &str {
        let mut start = 0;
        while let Some(n) = pat.prefix_len(substr(self, start, self.len())) {
            start += n;
        }
        let mut end = self.len();
        while end > start {
            match pat.suffix_len(substr(self, start, end)) {
                Some(n) => end -= n,
                None => break,
            }
        }
        substr(self, start, end)
    }

    /// The string without the matches of `pat` it starts with, one after
    /// another.
    pub fn trim_start_matches<P: Pattern>(&self, mut pat: P) -> &str {
        let mut start = 0;
        while let Some(n) = pat.prefix_len(substr(self, start, self.len())) {
            if n == 0 {
                break;
            }
            start += n;
        }
        substr(self, start, self.len())
    }

    /// The string without the matches of `pat` it ends with, one after
    /// another.
    pub fn trim_end_matches<P: Pattern>(&self, mut pat: P) -> &str {
        let mut end = self.len();
        while let Some(n) = pat.suffix_len(substr(self, 0, end)) {
            if n == 0 {
                break;
            }
            end -= n;
        }
        substr(self, 0, end)
    }

    /// The part of the string a range of byte offsets gives, if it is
    /// within it and at character boundaries.
    pub fn get<I: SliceIndex<str>>(&self, index: I) -> Option<&I::Output> {
        index.get(self)
    }

    /// A mutable substring, if the range is within UTF-8 boundaries.
    pub fn get_mut<I: SliceIndex<str>>(&mut self, index: I) -> Option<&mut I::Output> {
        index.get_mut(self)
    }

    /// # Safety
    /// The index must be in bounds and at UTF-8 character boundaries.
    pub unsafe fn get_unchecked<I: SliceIndex<str>>(&self, index: I) -> &I::Output {
        // SAFETY: the caller guarantees a valid substring index.
        unsafe { index.get(self).unwrap_unchecked() }
    }

    /// # Safety
    /// The index must be in bounds and at UTF-8 character boundaries.
    pub unsafe fn get_unchecked_mut<I: SliceIndex<str>>(&mut self, index: I) -> &mut I::Output {
        // SAFETY: the caller guarantees a valid substring index.
        unsafe { index.get_mut(self).unwrap_unchecked() }
    }

    /// The string split at byte `mid`, which must be a character
    /// boundary (or this panics).
    #[track_caller]
    pub const fn split_at(&self, mid: usize) -> (&str, &str) {
        match self.split_at_checked(mid) {
            Some(parts) => parts,
            None => panic("failed to slice string"),
        }
    }

    /// Splits at a byte offset if it is in bounds and a character boundary.
    pub const fn split_at_checked(&self, mid: usize) -> Option<(&str, &str)> {
        if self.is_char_boundary(mid) {
            let (left, right) = self.as_bytes().split_at(mid);
            // SAFETY: both halves start and end at UTF-8 character boundaries.
            Some(unsafe { (from_utf8_unchecked(left), from_utf8_unchecked(right)) })
        } else { None }
    }

    /// Splits the string mutably at a character boundary.
    #[track_caller]
    pub const fn split_at_mut(&mut self, mid: usize) -> (&mut str, &mut str) {
        match self.split_at_mut_checked(mid) {
            Some(parts) => parts,
            None => panic("failed to slice string"),
        }
    }

    /// Splits the string mutably if `mid` is a character boundary in range.
    pub const fn split_at_mut_checked(&mut self, mid: usize) -> Option<(&mut str, &mut str)> {
        let bytes = self as *mut str as *mut [u8];
        let len = bytes.len();
        let start = bytes.cast::<u8>();
        if mid > len {
            return None;
        }
        // SAFETY: the read is in bounds. The two ranges are disjoint and
        // each contains complete UTF-8 sequences after the boundary check.
        unsafe {
            if mid < len && is_continuation(start.add(mid).read()) {
                return None;
            }
            Some((
                from_utf8_unchecked_mut(crate::slice::from_raw_parts_mut(start, mid)),
                from_utf8_unchecked_mut(crate::slice::from_raw_parts_mut(start.add(mid), len - mid)),
            ))
        }
    }

    /// # Safety
    /// The ordered indices must be in bounds and on UTF-8 boundaries.
    #[deprecated(note = "use `get_unchecked` instead")]
    pub unsafe fn slice_unchecked(&self, begin: usize, end: usize) -> &str {
        // SAFETY: the caller guarantees `begin..end` indexes a valid substring.
        unsafe { self.get_unchecked(begin..end) }
    }

    /// # Safety
    /// The ordered indices must be in bounds and on UTF-8 boundaries.
    #[deprecated(note = "use `get_unchecked_mut` instead")]
    pub unsafe fn slice_mut_unchecked(&mut self, begin: usize, end: usize) -> &mut str {
        // SAFETY: the caller guarantees `begin..end` indexes a valid substring.
        unsafe { self.get_unchecked_mut(begin..end) }
    }

    /// Returns the byte range occupied by a substring in this string.
    pub fn substr_range(&self, substring: &str) -> Option<crate::range::Range<usize>> {
        self.as_bytes().subslice_range(substring.as_bytes())
    }

    /// The string without leading whitespace.
    pub fn trim_start(&self) -> &str {
        let bytes = self.as_bytes();
        let mut start = 0;
        while start < bytes.len() && !bytes[start].is_ascii_graphic() {
            let space = whitespace_len(bytes, start);
            if space == 0 {
                break;
            }
            start += space;
        }
        // SAFETY: only whole characters come before `start`.
        unsafe { from_utf8_unchecked(crate::intrinsics::subslice(bytes, start, bytes.len())) }
    }

    /// The string without trailing whitespace.
    pub fn trim_end(&self) -> &str {
        let mut iter = self.char_indices();
        while let Some((at, c)) = iter.next_back() {
            if !c.is_whitespace() {
                return substr(self, 0, at + c.len_utf8());
            }
        }
        substr(self, 0, 0)
    }

    /// The string without leading and trailing whitespace.
    pub fn trim(&self) -> &str {
        self.trim_start().trim_end()
    }

    /// The string without leading and trailing ASCII whitespace.
    pub const fn trim_ascii(&self) -> &str {
        let bytes = self.as_bytes();
        let mut start = 0;
        let mut end = bytes.len();
        while start < end && bytes[start].is_ascii_whitespace() { start += 1; }
        while start < end && bytes[end - 1].is_ascii_whitespace() { end -= 1; }
        // SAFETY: ASCII whitespace is a single UTF-8 byte, so removing it
        // cannot split a scalar or change the validity of the remaining text.
        unsafe { from_utf8_unchecked(crate::intrinsics::subslice(bytes, start, end)) }
    }

    /// The parts of the string between the matches of `pat`.
    pub fn split<P: Pattern>(&self, pat: P) -> Split<'_, P> {
        Split { inner: SplitInternal::new(self, pat, true) }
    }

    /// The parts of the string between the matches of `pat`, from the
    /// end.
    pub fn rsplit<P: Pattern>(&self, pat: P) -> RSplit<'_, P> {
        RSplit { inner: SplitInternal::new(self, pat, true) }
    }

    /// The parts of the string between the matches of `pat`, each ending
    /// with its match, as `split` gives them but without an empty last
    /// one.
    pub fn split_terminator<P: Pattern>(&self, pat: P) -> SplitTerminator<'_, P> {
        SplitTerminator { inner: SplitInternal::new(self, pat, false) }
    }

    /// Splits from the end, omitting the empty part after a final delimiter.
    pub fn rsplit_terminator<P: Pattern>(&self, pat: P) -> RSplitTerminator<'_, P> {
        RSplitTerminator { inner: SplitInternal::new(self, pat, false) }
    }

    /// The parts of the string between the matches of `pat`, each with
    /// the match that ends it.
    pub fn split_inclusive<P: Pattern>(&self, pat: P) -> SplitInclusive<'_, P> {
        SplitInclusive { inner: SplitInternal::new(self, pat, false) }
    }

    /// At most `n` parts of the string between the matches of `pat`, the
    /// last one the rest of it.
    pub fn splitn<P: Pattern>(&self, n: usize, pat: P) -> SplitN<'_, P> {
        SplitN { inner: SplitInternal::new(self, pat, true), count: n }
    }

    /// At most `n` parts of the string between the matches of `pat`,
    /// from the end, the last one the rest of it.
    pub fn rsplitn<P: Pattern>(&self, n: usize, pat: P) -> RSplitN<'_, P> {
        RSplitN { inner: SplitInternal::new(self, pat, true), count: n }
    }

    /// The matches of `pat`.
    pub fn matches<P: Pattern>(&self, pat: P) -> Matches<'_, P> {
        Matches { inner: MatchesInternal::new(self, pat) }
    }

    /// The matches of `pat` from the end.
    pub fn rmatches<P: Pattern>(&self, pat: P) -> RMatches<'_, P> {
        RMatches { inner: MatchesInternal::new(self, pat) }
    }

    /// The matches of `pat` and the byte offsets they start at.
    pub fn match_indices<P: Pattern>(&self, pat: P) -> MatchIndices<'_, P> {
        MatchIndices { inner: MatchesInternal::new(self, pat) }
    }

    /// The matches of `pat` and the byte offsets they start at, from the
    /// end.
    pub fn rmatch_indices<P: Pattern>(&self, pat: P) -> RMatchIndices<'_, P> {
        RMatchIndices { inner: MatchesInternal::new(self, pat) }
    }

    /// The lines of the string, without their `\n` or `\r\n`; a final
    /// line ending ends the last line rather than starting an empty one.
    pub fn lines(&self) -> Lines<'_> {
        Lines { rest: self }
    }

    /// Iterates over lines separated by LF or CRLF.
    #[deprecated(note = "use `lines` instead")]
    pub fn lines_any(&self) -> LinesAny<'_> {
        LinesAny(self.lines())
    }

    /// The parts of the string between runs of whitespace.
    pub fn split_whitespace(&self) -> SplitWhitespace<'_> {
        SplitWhitespace { rest: self }
    }

    /// Splits at runs of ASCII whitespace, skipping empty pieces.
    pub fn split_ascii_whitespace(&self) -> SplitAsciiWhitespace<'_> {
        SplitAsciiWhitespace { rest: self.as_bytes() }
    }

    #[deprecated(note = "superseded by `trim_start`")]
    pub fn trim_left(&self) -> &str { self.trim_start() }
    #[deprecated(note = "superseded by `trim_end`")]
    pub fn trim_right(&self) -> &str { self.trim_end() }
    #[deprecated(note = "superseded by `trim_start_matches`")]
    pub fn trim_left_matches<P: Pattern>(&self, pat: P) -> &str { self.trim_start_matches(pat) }
    #[deprecated(note = "superseded by `trim_end_matches`")]
    pub fn trim_right_matches<P: Pattern>(&self, pat: P) -> &str { self.trim_end_matches(pat) }

    /// The string's characters, each escaped as `char::escape_debug` would.
    pub fn escape_debug(&self) -> EscapeDebug<'_> {
        EscapeDebug { chars: self.chars(), current: None }
    }
    /// The string's characters, each escaped as `char::escape_default`.
    pub fn escape_default(&self) -> EscapeDefault<'_> {
        EscapeDefault { chars: self.chars(), current: None }
    }

    /// Escapes each character using its Unicode code point.
    pub fn escape_unicode(&self) -> EscapeUnicode<'_> {
        EscapeUnicode { chars: self.chars(), current: None }
    }
    /// The string as UTF-16 code units.
    pub fn encode_utf16(&self) -> EncodeUtf16<'_> {
        EncodeUtf16 { chars: self.chars(), extra: 0 }
    }
    /// Removes leading ASCII whitespace.
    pub const fn trim_ascii_start(&self) -> &str {
        // SAFETY: removing ASCII bytes from the front keeps valid UTF-8.
        unsafe { from_utf8_unchecked(self.as_bytes().trim_ascii_start()) }
    }
    /// Removes trailing ASCII whitespace.
    pub const fn trim_ascii_end(&self) -> &str {
        // SAFETY: removing ASCII bytes from the back keeps valid UTF-8.
        unsafe { from_utf8_unchecked(self.as_bytes().trim_ascii_end()) }
    }
}

/// Pieces of a string between runs of ASCII whitespace.
#[derive(Clone, Debug)]
pub struct SplitAsciiWhitespace<'a> { rest: &'a [u8] }
impl<'a> Iterator for SplitAsciiWhitespace<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_ascii_start();
        if rest.is_empty() { self.rest = rest; return None; }
        let end = rest.iter().position(|byte| byte.is_ascii_whitespace()).unwrap_or(rest.len());
        self.rest = &rest[end..];
        // SAFETY: splitting at ASCII bytes keeps valid UTF-8.
        Some(unsafe { from_utf8_unchecked(&rest[..end]) })
    }
}
impl<'a> DoubleEndedIterator for SplitAsciiWhitespace<'a> {
    fn next_back(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_ascii_end();
        if rest.is_empty() { self.rest = rest; return None; }
        let start = rest.iter().rposition(|byte| byte.is_ascii_whitespace()).map_or(0, |index| index + 1);
        self.rest = &rest[..start];
        // SAFETY: splitting at ASCII bytes keeps valid UTF-8.
        Some(unsafe { from_utf8_unchecked(&rest[start..]) })
    }
}
impl crate::iter::FusedIterator for SplitAsciiWhitespace<'_> {}

/// What [`str::escape_debug`] gives.
#[derive(Clone, Debug)]
pub struct EscapeDebug<'a> { chars: Chars<'a>, current: Option<crate::char::EscapeDebug> }
impl<'a> Iterator for EscapeDebug<'a> {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(current) = &mut self.current {
                if let Some(c) = current.next() { return Some(c); }
            }
            let c = self.chars.next()?;
            self.current = Some(c.escape_debug());
        }
    }
}
impl crate::iter::FusedIterator for EscapeDebug<'_> {}
impl crate::fmt::Display for EscapeDebug<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        for c in self.clone() { crate::fmt::Write::write_char(f, c)?; }
        Ok(())
    }
}

/// What [`str::escape_default`] gives.
#[derive(Clone, Debug)]
pub struct EscapeDefault<'a> { chars: Chars<'a>, current: Option<crate::char::EscapeDefault> }
impl<'a> Iterator for EscapeDefault<'a> {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(current) = &mut self.current {
                if let Some(c) = current.next() { return Some(c); }
            }
            self.current = Some(self.chars.next()?.escape_default());
        }
    }
}
impl crate::iter::FusedIterator for EscapeDefault<'_> {}
impl crate::fmt::Display for EscapeDefault<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        for c in self.clone() { crate::fmt::Write::write_char(f, c)?; }
        Ok(())
    }
}

/// A string's hexadecimal Unicode escapes.
#[derive(Clone, Debug)]
pub struct EscapeUnicode<'a> { chars: Chars<'a>, current: Option<crate::char::EscapeUnicode> }

impl Iterator for EscapeUnicode<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(current) = &mut self.current {
                if let Some(character) = current.next() { return Some(character); }
            }
            self.current = Some(self.chars.next()?.escape_unicode());
        }
    }
}

impl crate::iter::FusedIterator for EscapeUnicode<'_> {}

impl crate::fmt::Display for EscapeUnicode<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        for character in self.clone() {
            crate::fmt::Write::write_char(f, character)?;
        }
        Ok(())
    }
}

/// What [`str::encode_utf16`] gives.
#[derive(Clone, Debug)]
pub struct EncodeUtf16<'a> { chars: Chars<'a>, extra: u16 }
impl<'a> Iterator for EncodeUtf16<'a> {
    type Item = u16;
    fn next(&mut self) -> Option<u16> {
        if self.extra != 0 {
            let unit = self.extra;
            self.extra = 0;
            return Some(unit);
        }
        let (first, second) = self.chars.next()?.utf16_units();
        self.extra = second;
        Some(first)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let (low, high) = self.chars.size_hint();
        let extra = if self.extra == 0 { 0 } else { 1 };
        (low + extra, high.and_then(|n| n.checked_mul(2)).and_then(|n| n.checked_add(extra)))
    }
}
impl crate::iter::FusedIterator for EncodeUtf16<'_> {}

fn get_substr(s: &str, start: usize, end: usize) -> Option<&str> {
    if start <= end && s.is_char_boundary(start) && s.is_char_boundary(end) {
        // SAFETY: the checked range contains a whole UTF-8 substring.
        Some(unsafe { from_utf8_unchecked(&s.as_bytes()[start..end]) })
    } else { None }
}

fn get_substr_mut(s: &mut str, start: usize, end: usize) -> Option<&mut str> {
    if start <= end && s.is_char_boundary(start) && s.is_char_boundary(end) {
        // SAFETY: both boundaries were checked and the returned view requires
        // mutations to preserve UTF-8, just as the original mutable string does.
        Some(unsafe { from_utf8_unchecked_mut(&mut s.as_bytes_mut()[start..end]) })
    } else { None }
}

#[track_caller]
fn substr_mut(s: &mut str, start: usize, end: usize) -> &mut str {
    if start > end || !s.is_char_boundary(start) || !s.is_char_boundary(end) {
        slice_error_fail(s, start, end)
    }
    // SAFETY: the range is checked, and mutable str preserves UTF-8 validity.
    unsafe { from_utf8_unchecked_mut(crate::intrinsics::subslice_mut(s.as_bytes_mut(), start, end)) }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for Range<usize> {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        let start = self.start; let end = self.end;
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        let start = self.start; let end = self.end;
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        let start = self.start; let end = self.end;
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        let start = self.start; let end = self.end;
        substr_mut(s, start, end)
    }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for RangeTo<usize> {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        let start = 0; let end = self.end;
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        let start = 0; let end = self.end;
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        let start = 0; let end = self.end;
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        let start = 0; let end = self.end;
        substr_mut(s, start, end)
    }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for RangeFrom<usize> {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        let start = self.start; let end = s.len();
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        let start = self.start; let end = s.len();
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        let start = self.start; let end = s.len();
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        let start = self.start; let end = s.len();
        substr_mut(s, start, end)
    }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for RangeFull {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        let start = 0; let end = s.len();
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        let start = 0; let end = s.len();
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        let start = 0; let end = s.len();
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        let start = 0; let end = s.len();
        substr_mut(s, start, end)
    }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for RangeInclusive<usize> {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        if self.end == usize::MAX { return None; }
        let start = if self.exhausted { self.end + 1 } else { self.start }; let end = self.end + 1;
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        if self.end == usize::MAX { return None; }
        let start = if self.exhausted { self.end + 1 } else { self.start }; let end = self.end + 1;
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        if self.end == usize::MAX { panic("attempted to index str up to maximum usize"); }
        let start = if self.exhausted { self.end + 1 } else { self.start }; let end = self.end + 1;
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        if self.end == usize::MAX { panic("attempted to index str up to maximum usize"); }
        let start = if self.exhausted { self.end + 1 } else { self.start }; let end = self.end + 1;
        substr_mut(s, start, end)
    }
}

// SAFETY: every returned substring has checked bounds and UTF-8 boundaries.
unsafe impl SliceIndex<str> for RangeToInclusive<usize> {
    type Output = str;
    fn get(self, s: &str) -> Option<&str> {
        if self.end == usize::MAX { return None; }
        let start = 0; let end = self.end + 1;
        get_substr(s, start, end)
    }
    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        if self.end == usize::MAX { return None; }
        let start = 0; let end = self.end + 1;
        get_substr_mut(s, start, end)
    }
    #[track_caller]
    fn index(self, s: &str) -> &str {
        if self.end == usize::MAX { panic("attempted to index str up to maximum usize"); }
        let start = 0; let end = self.end + 1;
        substr(s, start, end)
    }
    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        if self.end == usize::MAX { panic("attempted to index str up to maximum usize"); }
        let start = 0; let end = self.end + 1;
        substr_mut(s, start, end)
    }
}

/// The length of the whitespace character that starts at `at` in the bytes of
/// a string, or 0 if none does, also where `at` is inside a character: no
/// whitespace starts with a byte that continues one.
#[inline]
fn whitespace_len(bytes: &[u8], at: usize) -> usize {
    let byte = bytes[at];
    if byte < 0x80 {
        return (byte == b' ' || byte.wrapping_sub(9) < 5) as usize;
    }
    if byte == 0xC2 || byte.wrapping_sub(0xE1) < 3 { wide_whitespace_len(bytes, at) } else { 0 }
}

/// [`whitespace_len`] of a character that starts with one of the bytes that
/// whitespace outside of ASCII starts with.
#[inline(never)]
fn wide_whitespace_len(bytes: &[u8], at: usize) -> usize {
    match &bytes[at..] {
        [0xC2, 0x85 | 0xA0, ..] => 2,
        [0xE1, 0x9A, 0x80, ..]
        | [0xE2, 0x80, 0x80..=0x8A | 0xA8 | 0xA9 | 0xAF, ..]
        | [0xE2, 0x81, 0x9F, ..]
        | [0xE3, 0x80, 0x80, ..] => 3,
        _ => 0,
    }
}

/// `&s[start..end]`, which panics, as rustc's does, unless both are
/// within the string and at character boundaries.
#[track_caller]
fn substr(s: &str, start: usize, end: usize) -> &str {
    if start > end || !s.is_char_boundary(start) || !s.is_char_boundary(end) {
        slice_error_fail(s, start, end)
    }
    unsafe { from_utf8_unchecked(crate::intrinsics::subslice(s.as_bytes(), start, end)) }
}

/// `&s[start..end]`, unchecked.
///
/// # Safety
///
/// `start <= end <= s.len()`, and both are at character boundaries.
#[inline]
unsafe fn trusted_substr(s: &str, start: usize, end: usize) -> &str {
    // SAFETY: the caller's contract.
    unsafe { from_utf8_unchecked(crate::intrinsics::subslice(s.as_bytes(), start, end)) }
}

/// rustc's messages for a range not within a string, or not at its
/// characters' boundaries.
#[track_caller]
fn slice_error_fail(s: &str, begin: usize, end: usize) -> ! {
    let len = s.len();
    if begin > len {
        crate::panicking::panic_fmt(format_args!(
            "start byte index {begin} is out of bounds for string of length {len}"
        ))
    }
    if end > len {
        crate::panicking::panic_fmt(format_args!(
            "end byte index {end} is out of bounds for string of length {len}"
        ))
    }
    if begin > end {
        crate::panicking::panic_fmt(format_args!("byte range starts at {begin} but ends at {end}"))
    }
    let (which, index) = if !s.is_char_boundary(begin) { ("start", begin) } else { ("end", end) };
    let mut floor = index;
    while !s.is_char_boundary(floor) {
        floor -= 1;
    }
    let mut ceil = index;
    while !s.is_char_boundary(ceil) {
        ceil += 1;
    }
    let ch = crate::fmt::decode_char(s.as_bytes(), floor);
    let range = floor..ceil;
    crate::panicking::panic_fmt(format_args!(
        "{which} byte index {index} is not a char boundary; it is inside {ch:?} (bytes {range:?} of string)"
    ))
}

// SAFETY: check the byte range and UTF-8 boundaries before returning either
// view. The mutable view retains the caller's exclusive borrow.
unsafe impl SliceIndex<str> for (Bound<usize>, Bound<usize>) {
    type Output = str;

    fn get(self, s: &str) -> Option<&str> {
        let range = crate::slice::tuple_range_checked(self, s.len())?;
        get_substr(s, range.start, range.end)
    }

    fn get_mut(self, s: &mut str) -> Option<&mut str> {
        let range = crate::slice::tuple_range_checked(self, s.len())?;
        get_substr_mut(s, range.start, range.end)
    }

    #[track_caller]
    fn index(self, s: &str) -> &str {
        let range = crate::slice::range(self, ..s.len());
        substr(s, range.start, range.end)
    }

    #[track_caller]
    fn index_mut(self, s: &mut str) -> &mut str {
        let range = crate::slice::range(self, ..s.len());
        substr_mut(s, range.start, range.end)
    }
}

impl<I: SliceIndex<str>> Index<I> for str {
    type Output = I::Output;
    #[track_caller]
    fn index(&self, index: I) -> &I::Output { index.index(self) }
}
impl<I: SliceIndex<str>> IndexMut<I> for str {
    #[track_caller]
    fn index_mut(&mut self, index: I) -> &mut I::Output { index.index_mut(self) }
}

/// A pattern searched for in a string from both ends, as rustc's
/// `Searcher`s do: what is left to search is `haystack[front..back]`.
struct Searcher<'a, P> {
    haystack: &'a str,
    pat: P,
    front: usize,
    back: usize,
    /// Set once an empty match at an end leaves nothing to search.
    done: bool,
}

impl<'a, P: Pattern> Searcher<'a, P> {
    fn new(haystack: &'a str, pat: P) -> Searcher<'a, P> {
        Searcher { haystack, pat, front: 0, back: haystack.len(), done: false }
    }

    /// The next match from the front. After an empty one, the search
    /// goes on past the character after it, as rustc's does.
    fn next_match(&mut self) -> Option<(usize, usize)> {
        if self.done {
            return None;
        }
        let Some((a, b)) = self.pat.next_match_in(self.haystack, self.front, self.back) else {
            self.front = self.back;
            return None;
        };
        if a != b {
            self.front = b;
        } else if b < self.back {
            self.front = b + decode_at(self.haystack.as_bytes(), b).1;
        } else {
            self.done = true;
        }
        Some((a, b))
    }

    /// The next match from the back.
    fn next_match_back(&mut self) -> Option<(usize, usize)> {
        if self.done {
            return None;
        }
        let Some((a, b)) = self.pat.next_match_back_in(self.haystack, self.front, self.back) else {
            self.back = self.front;
            return None;
        };
        if a != b {
            self.back = a;
        } else if a > self.front {
            self.back = decode_before(self.haystack.as_bytes(), a).1;
        } else {
            self.done = true;
        }
        Some((a, b))
    }
}

impl<'a, P: Clone> Clone for Searcher<'a, P> {
    fn clone(&self) -> Searcher<'a, P> {
        Searcher {
            haystack: self.haystack,
            pat: self.pat.clone(),
            front: self.front,
            back: self.back,
            done: self.done,
        }
    }
}

impl<P: Pattern> crate::fmt::Debug for Searcher<'_, P> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        let state =
            SearchState { haystack: self.haystack, rest: self.front..self.back, done: self.done };
        self.pat.fmt_searcher(&state, f)
    }
}

/// The parts of a string between a pattern's matches, from either end:
/// rustc's `SplitInternal`, which `split` and its relatives are made of.
struct SplitInternal<'a, P> {
    searcher: Searcher<'a, P>,
    /// Where the part the front gives next starts.
    start: usize,
    /// Where the part the back gives next ends.
    end: usize,
    /// Whether an empty last part is given.
    allow_trailing_empty: bool,
    finished: bool,
}

impl<'a, P: Pattern> SplitInternal<'a, P> {
    fn new(haystack: &'a str, pat: P, allow_trailing_empty: bool) -> SplitInternal<'a, P> {
        SplitInternal {
            searcher: Searcher::new(haystack, pat),
            start: 0,
            end: haystack.len(),
            allow_trailing_empty,
            finished: false,
        }
    }

    /// The text between two positions of `start`, `end` and the matches.
    fn part(&self, from: usize, to: usize) -> &'a str {
        // SAFETY: matches are within `start..end`, in order, and all of these
        // are at character boundaries of the haystack.
        unsafe { trusted_substr(self.searcher.haystack, from, to) }
    }

    /// What is left between the parts given, once.
    fn get_end(&mut self) -> Option<&'a str> {
        if !self.finished {
            self.finished = true;
            if self.allow_trailing_empty || self.end > self.start {
                return Some(self.part(self.start, self.end));
            }
        }
        None
    }

    fn next(&mut self) -> Option<&'a str> {
        if self.finished {
            return None;
        }
        match self.searcher.next_match() {
            Some((a, b)) => {
                let part = self.part(self.start, a);
                self.start = b;
                Some(part)
            }
            None => self.get_end(),
        }
    }

    fn next_inclusive(&mut self) -> Option<&'a str> {
        if self.finished {
            return None;
        }
        match self.searcher.next_match() {
            Some((_, b)) => {
                let part = self.part(self.start, b);
                self.start = b;
                Some(part)
            }
            None => self.get_end(),
        }
    }

    fn next_back(&mut self) -> Option<&'a str> {
        if self.finished {
            return None;
        }
        if !self.allow_trailing_empty {
            self.allow_trailing_empty = true;
            match self.next_back() {
                Some(part) if !part.is_empty() => return Some(part),
                _ => {
                    if self.finished {
                        return None;
                    }
                }
            }
        }
        match self.searcher.next_match_back() {
            Some((a, b)) => {
                let part = self.part(b, self.end);
                self.end = a;
                Some(part)
            }
            None => {
                self.finished = true;
                Some(self.part(self.start, self.end))
            }
        }
    }

    fn next_back_inclusive(&mut self) -> Option<&'a str> {
        if self.finished {
            return None;
        }
        if !self.allow_trailing_empty {
            self.allow_trailing_empty = true;
            match self.next_back_inclusive() {
                Some(part) if !part.is_empty() => return Some(part),
                _ => {
                    if self.finished {
                        return None;
                    }
                }
            }
        }
        match self.searcher.next_match_back() {
            Some((_, b)) => {
                let part = self.part(b, self.end);
                self.end = b;
                Some(part)
            }
            None => {
                self.finished = true;
                Some(self.part(self.start, self.end))
            }
        }
    }
}

impl<'a, P: Clone> Clone for SplitInternal<'a, P> {
    fn clone(&self) -> SplitInternal<'a, P> {
        SplitInternal {
            searcher: self.searcher.clone(),
            start: self.start,
            end: self.end,
            allow_trailing_empty: self.allow_trailing_empty,
            finished: self.finished,
        }
    }
}

impl<P: Pattern> crate::fmt::Debug for SplitInternal<'_, P> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("SplitInternal")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("matcher", &self.searcher)
            .field("allow_trailing_empty", &self.allow_trailing_empty)
            .field("finished", &self.finished)
            .finish()
    }
}

/// Prints the pattern iterators as rustc's, which are tuples around their
/// internal iterators.
macro_rules! debug_pattern_iterators {
    ($($name:ident),+) => {$(
        impl<P: Pattern> crate::fmt::Debug for $name<'_, P> {
            fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.inner).finish()
            }
        }
    )+};
    (counted $($name:ident),+) => {$(
        impl<P: Pattern> crate::fmt::Debug for $name<'_, P> {
            fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
                let inner = SplitNInternal { iter: &self.inner, count: self.count };
                f.debug_tuple(stringify!($name)).field(&inner).finish()
            }
        }
    )+};
    (matches $internal:literal $($name:ident),+) => {$(
        impl<P: Pattern> crate::fmt::Debug for $name<'_, P> {
            fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
                f.debug_tuple(stringify!($name))
                    .field(&MatchesDebug($internal, &self.inner.searcher))
                    .finish()
            }
        }
    )+};
}
debug_pattern_iterators!(Split, RSplit, SplitTerminator, RSplitTerminator);
debug_pattern_iterators!(counted SplitN, RSplitN);
debug_pattern_iterators!(matches "MatchesInternal" Matches, RMatches);
debug_pattern_iterators!(matches "MatchIndicesInternal" MatchIndices, RMatchIndices);

impl<P: Pattern> crate::fmt::Debug for SplitInclusive<'_, P> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("SplitInclusive").field("0", &self.inner).finish()
    }
}

#[derive(Debug)]
struct SplitNInternal<'a, I> {
    iter: &'a I,
    count: usize,
}

struct MatchesDebug<'a, S>(&'static str, &'a S);
impl<S: crate::fmt::Debug> crate::fmt::Debug for MatchesDebug<'_, S> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_tuple(self.0).field(self.1).finish()
    }
}

/// An iterator over the parts of a string between the matches of a
/// pattern: what [`str::split`] gives.
pub struct Split<'a, P> {
    inner: SplitInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for Split<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.inner.next()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for Split<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        self.inner.next_back()
    }
}

impl<'a, P: Clone> Clone for Split<'a, P> {
    fn clone(&self) -> Split<'a, P> {
        Split { inner: self.inner.clone() }
    }
}

/// [`str::rsplit`]'s iterator: [`Split`]'s parts from the end.
pub struct RSplit<'a, P> {
    inner: SplitInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for RSplit<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.inner.next_back()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for RSplit<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        self.inner.next()
    }
}

impl<'a, P: Clone> Clone for RSplit<'a, P> {
    fn clone(&self) -> RSplit<'a, P> {
        RSplit { inner: self.inner.clone() }
    }
}

/// [`str::split_terminator`]'s iterator: [`Split`]'s parts without an
/// empty last one.
pub struct SplitTerminator<'a, P> {
    inner: SplitInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for SplitTerminator<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.inner.next()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for SplitTerminator<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        self.inner.next_back()
    }
}

impl<'a, P: Clone> Clone for SplitTerminator<'a, P> {
    fn clone(&self) -> SplitTerminator<'a, P> {
        SplitTerminator { inner: self.inner.clone() }
    }
}

/// The parts of a string split from the end without a trailing empty part.
pub struct RSplitTerminator<'a, P> { inner: SplitInternal<'a, P> }

impl<'a, P: Pattern> Iterator for RSplitTerminator<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> { self.inner.next_back() }
}

impl<'a, P: CharPattern> DoubleEndedIterator for RSplitTerminator<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> { self.inner.next() }
}

impl<'a, P: Clone> Clone for RSplitTerminator<'a, P> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}

impl<P: Pattern> crate::iter::FusedIterator for RSplitTerminator<'_, P> {}

/// [`str::split_inclusive`]'s iterator: parts that end with the match
/// that ends them.
pub struct SplitInclusive<'a, P> {
    inner: SplitInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for SplitInclusive<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.inner.next_inclusive()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for SplitInclusive<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        self.inner.next_back_inclusive()
    }
}

impl<'a, P: Clone> Clone for SplitInclusive<'a, P> {
    fn clone(&self) -> SplitInclusive<'a, P> {
        SplitInclusive { inner: self.inner.clone() }
    }
}

/// [`str::splitn`]'s iterator.
pub struct SplitN<'a, P> {
    inner: SplitInternal<'a, P>,
    count: usize,
}

impl<'a, P: Pattern> Iterator for SplitN<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self.count {
            0 => None,
            1 => {
                self.count = 0;
                self.inner.get_end()
            }
            _ => {
                self.count -= 1;
                self.inner.next()
            }
        }
    }
}

impl<'a, P: Clone> Clone for SplitN<'a, P> {
    fn clone(&self) -> SplitN<'a, P> {
        SplitN { inner: self.inner.clone(), count: self.count }
    }
}

/// [`str::rsplitn`]'s iterator.
pub struct RSplitN<'a, P> {
    inner: SplitInternal<'a, P>,
    count: usize,
}

impl<'a, P: Pattern> Iterator for RSplitN<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self.count {
            0 => None,
            1 => {
                self.count = 0;
                self.inner.get_end()
            }
            _ => {
                self.count -= 1;
                self.inner.next_back()
            }
        }
    }
}

impl<'a, P: Clone> Clone for RSplitN<'a, P> {
    fn clone(&self) -> RSplitN<'a, P> {
        RSplitN { inner: self.inner.clone(), count: self.count }
    }
}

/// A pattern's matches in a string, from either end.
struct MatchesInternal<'a, P> {
    searcher: Searcher<'a, P>,
}

impl<'a, P: Pattern> MatchesInternal<'a, P> {
    fn new(haystack: &'a str, pat: P) -> MatchesInternal<'a, P> {
        MatchesInternal { searcher: Searcher::new(haystack, pat) }
    }

    fn next(&mut self) -> Option<(usize, &'a str)> {
        let (a, b) = self.searcher.next_match()?;
        // SAFETY: a match is in the haystack, at character boundaries.
        Some((a, unsafe { trusted_substr(self.searcher.haystack, a, b) }))
    }

    fn next_back(&mut self) -> Option<(usize, &'a str)> {
        let (a, b) = self.searcher.next_match_back()?;
        // SAFETY: a match is in the haystack, at character boundaries.
        Some((a, unsafe { trusted_substr(self.searcher.haystack, a, b) }))
    }
}

impl<'a, P: Clone> Clone for MatchesInternal<'a, P> {
    fn clone(&self) -> MatchesInternal<'a, P> {
        MatchesInternal { searcher: self.searcher.clone() }
    }
}

/// [`str::matches`]'s iterator.
pub struct Matches<'a, P> {
    inner: MatchesInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for Matches<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self.inner.next() {
            Some((_, m)) => Some(m),
            None => None,
        }
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for Matches<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        match self.inner.next_back() {
            Some((_, m)) => Some(m),
            None => None,
        }
    }
}

impl<'a, P: Clone> Clone for Matches<'a, P> {
    fn clone(&self) -> Matches<'a, P> {
        Matches { inner: self.inner.clone() }
    }
}

/// [`str::rmatches`]'s iterator.
pub struct RMatches<'a, P> {
    inner: MatchesInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for RMatches<'a, P> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        match self.inner.next_back() {
            Some((_, m)) => Some(m),
            None => None,
        }
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for RMatches<'a, P> {
    fn next_back(&mut self) -> Option<&'a str> {
        match self.inner.next() {
            Some((_, m)) => Some(m),
            None => None,
        }
    }
}

impl<'a, P: Clone> Clone for RMatches<'a, P> {
    fn clone(&self) -> RMatches<'a, P> {
        RMatches { inner: self.inner.clone() }
    }
}

/// [`str::match_indices`]'s iterator.
pub struct MatchIndices<'a, P> {
    inner: MatchesInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for MatchIndices<'a, P> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<(usize, &'a str)> {
        self.inner.next()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for MatchIndices<'a, P> {
    fn next_back(&mut self) -> Option<(usize, &'a str)> {
        self.inner.next_back()
    }
}

impl<'a, P: Clone> Clone for MatchIndices<'a, P> {
    fn clone(&self) -> MatchIndices<'a, P> {
        MatchIndices { inner: self.inner.clone() }
    }
}

/// [`str::rmatch_indices`]'s iterator.
pub struct RMatchIndices<'a, P> {
    inner: MatchesInternal<'a, P>,
}

impl<'a, P: Pattern> Iterator for RMatchIndices<'a, P> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<(usize, &'a str)> {
        self.inner.next_back()
    }
}

impl<'a, P: CharPattern> DoubleEndedIterator for RMatchIndices<'a, P> {
    fn next_back(&mut self) -> Option<(usize, &'a str)> {
        self.inner.next()
    }
}

impl<'a, P: Clone> Clone for RMatchIndices<'a, P> {
    fn clone(&self) -> RMatchIndices<'a, P> {
        RMatchIndices { inner: self.inner.clone() }
    }
}

/// An iterator over a string's lines: what [`str::lines`] gives.
#[derive(Clone, Debug)]
pub struct Lines<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Lines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let len = self.rest.len();
        if len == 0 {
            return None;
        }
        let (line, rest) = match bytes::find(b'\n', self.rest.as_bytes(), 0, self.rest.len()) {
            Some(i) => {
                let end = if i > 0 && self.rest.as_bytes()[i - 1] == b'\r' { i - 1 } else { i };
                // SAFETY: a line feed is at `i`, and `end` is where it or the
                // carriage return before it starts.
                unsafe { (trusted_substr(self.rest, 0, end), trusted_substr(self.rest, i + 1, len)) }
            }
            None => (self.rest, substr(self.rest, len, len)),
        };
        self.rest = rest;
        Some(line)
    }
}

impl<'a> DoubleEndedIterator for Lines<'a> {
    fn next_back(&mut self) -> Option<&'a str> {
        let len = self.rest.len();
        if len == 0 { return None; }
        let bytes = self.rest.as_bytes();
        let ends_with_lf = bytes[len - 1] == b'\n';
        let end = if ends_with_lf { len - 1 } else { len };
        let start = substr(self.rest, 0, end).rfind('\n').map_or(0, |newline| newline + 1);
        let line_end = if ends_with_lf && end > start && bytes[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        let line = substr(self.rest, start, line_end);
        self.rest = substr(self.rest, 0, start);
        Some(line)
    }
}

impl crate::iter::FusedIterator for Lines<'_> {}

/// The deprecated equivalent of `Lines`.
#[derive(Clone, Debug)]
#[deprecated(note = "use `Lines` instead")]
pub struct LinesAny<'a>(Lines<'a>);

#[allow(deprecated)]
impl<'a> Iterator for LinesAny<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> { self.0.next() }
}

#[allow(deprecated)]
impl<'a> DoubleEndedIterator for LinesAny<'a> {
    fn next_back(&mut self) -> Option<&'a str> { self.0.next_back() }
}

#[allow(deprecated)]
impl crate::iter::FusedIterator for LinesAny<'_> {}

/// An iterator over the parts of a string between runs of whitespace:
/// what [`str::split_whitespace`] gives.
#[derive(Clone, Debug)]
pub struct SplitWhitespace<'a> {
    rest: &'a str,
}

impl<'a> DoubleEndedIterator for SplitWhitespace<'a> {
    fn next_back(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_end();
        if rest.is_empty() {
            self.rest = rest;
            return None;
        }
        let mut chars = rest.char_indices();
        while let Some((at, c)) = chars.next_back() {
            if c.is_whitespace() {
                self.rest = substr(rest, 0, at);
                return Some(substr(rest, at + c.len_utf8(), rest.len()));
            }
        }
        self.rest = "";
        Some(rest)
    }
}

impl crate::iter::FusedIterator for SplitWhitespace<'_> {}

impl<'a> Iterator for SplitWhitespace<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_start();
        let bytes = rest.as_bytes();
        // No whitespace is left at the start.
        let mut end = !bytes.is_empty() as usize;
        let mut space = 0;
        loop {
            // One comparison says of most bytes of a text that they are none.
            while end < bytes.len() && bytes[end].is_ascii_graphic() {
                end += 1;
            }
            if end >= bytes.len() {
                break;
            }
            space = whitespace_len(bytes, end);
            if space != 0 {
                break;
            }
            end += 1;
        }
        // SAFETY: a whitespace character of `space` bytes starts at `end`, or
        // the string ends and `space` is 0.
        unsafe {
            self.rest = from_utf8_unchecked(crate::intrinsics::subslice(bytes, end + space, bytes.len()));
            if end == 0 { None } else { Some(from_utf8_unchecked(crate::intrinsics::subslice(bytes, 0, end))) }
        }
    }
}

/// An iterator over a string's bytes: what [`str::bytes`] gives.
pub struct Bytes<'a> {
    bytes: &'a [u8],
    // `front <= back <= bytes.len()`.
    front: usize,
    back: usize,
}

impl crate::fmt::Debug for Bytes<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        let bytes: &[u8] = &self.bytes[self.front..self.back];
        let remaining = bytes.iter().copied();
        f.debug_tuple("Bytes").field(&remaining).finish()
    }
}

impl crate::iter::FusedIterator for Bytes<'_> {}

impl<'a> Iterator for Bytes<'a> {
    type Item = u8;
    const __TRUSTED_LEN: bool = true;
    const __RANDOM_ACCESS: bool = true;
    const __MAY_HAVE_SIDE_EFFECT: bool = false;

    fn next(&mut self) -> Option<u8> {
        if self.front < self.back {
            let at = self.front;
            self.front += 1;
            // SAFETY: `at` is below `back`, which is at most the length.
            Some(unsafe { *self.bytes.as_ptr().add(at) })
        } else {
            None
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.back - self.front;
        (n, Some(n))
    }

    fn __iterator_get_unchecked(&mut self, idx: usize) -> u8 {
        // SAFETY: the trusted random-access caller asks for remaining bytes.
        unsafe { *self.bytes.as_ptr().add(self.front + idx) }
    }
}

impl<'a> ExactSizeIterator for Bytes<'a> {}

impl<'a> Clone for Bytes<'a> {
    fn clone(&self) -> Bytes<'a> {
        Bytes { bytes: self.bytes, front: self.front, back: self.back }
    }
}

impl<'a> DoubleEndedIterator for Bytes<'a> {
    fn next_back(&mut self) -> Option<u8> {
        if self.front < self.back {
            self.back -= 1;
            // SAFETY: `back` was above `front` and at most the length.
            Some(unsafe { *self.bytes.as_ptr().add(self.back) })
        } else {
            None
        }
    }
}

/// An iterator over a string's characters: what [`str::chars`] gives.
pub struct Chars<'a> {
    bytes: &'a [u8],
    // `front <= back <= bytes.len()`, and both are at character boundaries.
    front: usize,
    back: usize,
}

impl crate::fmt::Debug for Chars<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.write_str("Chars(")?;
        f.debug_list().entries(self.clone()).finish()?;
        f.write_str(")")
    }
}

impl crate::iter::FusedIterator for Chars<'_> {}

impl<'a> Iterator for Chars<'a> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        if self.front < self.back {
            // SAFETY: `front` is below `back`, which is at most the length.
            let first = unsafe { *self.bytes.as_ptr().add(self.front) };
            if first < 0x80 {
                self.front += 1;
                return Some(first as char);
            }
            let (c, width) = decode_wide(self.bytes, self.front);
            self.front += width;
            Some(c)
        } else {
            None
        }
    }

    /// At least a character per four bytes, at most one per byte.
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        ((len + 3) / 4, Some(len))
    }
}

impl<'a> Chars<'a> {
    /// The part of the string not yet gone through.
    pub fn as_str(&self) -> &'a str {
        unsafe { from_utf8_unchecked(&self.bytes[self.front..self.back]) }
    }
}

impl<'a> Clone for Chars<'a> {
    fn clone(&self) -> Chars<'a> {
        Chars { bytes: self.bytes, front: self.front, back: self.back }
    }
}

impl<'a> DoubleEndedIterator for Chars<'a> {
    fn next_back(&mut self) -> Option<char> {
        if self.front < self.back {
            let mut start = self.back - 1;
            // SAFETY: `start` is below `back`, which is at most the length.
            let last = unsafe { *self.bytes.as_ptr().add(start) };
            if last < 0x80 {
                self.back = start;
                return Some(last as char);
            }
            while is_continuation(self.bytes[start]) {
                start -= 1;
            }
            self.back = start;
            Some(decode_wide(self.bytes, start).0)
        } else {
            None
        }
    }
}

/// An iterator over a string's characters and their byte offsets: what
/// [`str::char_indices`] gives.
pub struct CharIndices<'a> {
    chars: Chars<'a>,
}

impl crate::fmt::Debug for CharIndices<'_> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("CharIndices").field("front_offset", &self.chars.front).field("iter", &self.chars).finish()
    }
}

impl crate::iter::FusedIterator for CharIndices<'_> {}

impl<'a> Iterator for CharIndices<'a> {
    type Item = (usize, char);

    fn next(&mut self) -> Option<(usize, char)> {
        let at = self.chars.front;
        match self.chars.next() {
            Some(c) => Some((at, c)),
            None => None,
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.chars.size_hint()
    }
}

impl<'a> CharIndices<'a> {
    /// The part of the string not yet gone through.
    pub fn as_str(&self) -> &'a str {
        self.chars.as_str()
    }

    /// The byte offset of the next character, or the length if there
    /// is none.
    pub fn offset(&self) -> usize {
        self.chars.front
    }
}

impl<'a> Clone for CharIndices<'a> {
    fn clone(&self) -> CharIndices<'a> {
        CharIndices { chars: self.chars.clone() }
    }
}

impl<'a> DoubleEndedIterator for CharIndices<'a> {
    fn next_back(&mut self) -> Option<(usize, char)> {
        match self.chars.next_back() {
            Some(c) => Some((self.chars.back, c)),
            None => None,
        }
    }
}

impl PartialEq for str {
    fn eq(&self, other: &str) -> bool {
        let (a, b) = (self.as_bytes(), other.as_bytes());
        a.len() == b.len() && bytes_at(a, 0, b)
    }
}

impl Eq for str {}

impl PartialOrd for str {
    fn partial_cmp(&self, other: &str) -> Option<Ordering> {
        Some(self.cmp(other))
    }

    fn lt(&self, other: &str) -> bool {
        bytes::is_less(self.as_bytes(), other.as_bytes())
    }
}

/// Byte by byte, which for UTF-8 is by code point.
impl Ord for str {
    fn cmp(&self, other: &str) -> Ordering {
        bytes::compare(self.as_bytes(), other.as_bytes())
    }
}

/// Parses a complete string into a value. Implementations choose their error.
pub trait FromStr: Sized {
    type Err;
    fn from_str(s: &str) -> Result<Self, Self::Err>;
}

impl str {
    pub fn parse<F: FromStr>(&self) -> Result<F, F::Err> { F::from_str(self) }
}

impl crate::error::Error for Utf8Error {}

/// Why parsing a `bool` failed: the string was neither "true" nor "false".
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseBoolError;
impl crate::fmt::Display for ParseBoolError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.pad("provided string was not `true` or `false`")
    }
}
impl crate::error::Error for ParseBoolError {}
impl FromStr for bool {
    type Err = ParseBoolError;
    fn from_str(s: &str) -> Result<bool, ParseBoolError> {
        match s {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(ParseBoolError),
        }
    }
}
