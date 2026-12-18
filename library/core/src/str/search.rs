// The Two-Way searcher is adapted from Rust core str/pattern.rs (Rust Project
// Contributors), MIT OR Apache-2.0.
//! Substring search in linear time, and the `Debug` output of the search
//! state of each pattern, as rustc's `Searcher`s print it.

use super::{decode_before, CharIndices, Chars};
use crate::cmp::{max, min};
use crate::fmt;
use crate::iter::Iterator;
use crate::ops::Range;
use crate::option::Option::{self, None, Some};
use crate::slice::bytes;

/// Needles up to this long are looked for by their last byte; the rest of
/// the needle is compared wherever that byte is.
const SHORT: usize = 16;

/// The first match of `needle` within `haystack[lo..hi]`.
pub(super) fn find(haystack: &str, needle: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let n = needle.len();
    if lo > hi || hi - lo < n {
        return None;
    }
    let (h, needle) = (haystack.as_bytes(), needle.as_bytes());
    let start = match n {
        0 => lo,
        1..=SHORT => {
            let mut at = lo + n - 1;
            loop {
                let last = bytes::find(needle[n - 1], h, at, hi)?;
                let start = last + 1 - n;
                // SAFETY: the `n` bytes that end with `last` are from `lo` on.
                if unsafe { bytes::equal(h.as_ptr().add(start), needle.as_ptr(), n - 1) } {
                    break start;
                }
                at = last + 1;
            }
        }
        _ => lo + TwoWay::new(needle).find(&h[lo..hi], needle)?,
    };
    Some((start, start + n))
}

/// The last match of `needle` within `haystack[lo..hi]`.
pub(super) fn rfind(haystack: &str, needle: &str, lo: usize, hi: usize) -> Option<(usize, usize)> {
    let n = needle.len();
    if lo > hi || hi - lo < n {
        return None;
    }
    let (h, needle) = (haystack.as_bytes(), needle.as_bytes());
    let start = match n {
        0 => hi,
        1..=SHORT => {
            let mut end = hi;
            loop {
                let last = bytes::rfind(needle[n - 1], h, lo + n - 1, end)?;
                let start = last + 1 - n;
                // SAFETY: the `n` bytes that end with `last` are from `lo` on.
                if unsafe { bytes::equal(h.as_ptr().add(start), needle.as_ptr(), n - 1) } {
                    break start;
                }
                end = last;
            }
        }
        _ => lo + TwoWay::new(needle).rfind(&h[lo..hi], needle)?,
    };
    Some((start, start + n))
}

/// A needle prepared for Crochemore and Perrin's Two-Way search.
///
/// The needle is split at a critical factorization: after a mismatch right
/// of it the search moves past the mismatch, and after one left of it by
/// the needle's period.
struct TwoWay {
    crit_pos: usize,
    /// The critical position for searching from the end.
    crit_pos_back: usize,
    period: usize,
    /// Bit `b % 64` is set for every byte `b` of the needle.
    byteset: u64,
    /// Whether `period` is a lower bound rather than the needle's period,
    /// so that how much already matched is not remembered.
    long_period: bool,
}

impl TwoWay {
    fn new(needle: &[u8]) -> TwoWay {
        let (crit_false, period_false) = maximal_suffix(needle, false);
        let (crit_true, period_true) = maximal_suffix(needle, true);
        let (crit_pos, period) = if crit_false > crit_true {
            (crit_false, period_false)
        } else {
            (crit_true, period_true)
        };
        if needle[..crit_pos] == needle[period..period + crit_pos] {
            let crit_pos_back = needle.len()
                - max(
                    reverse_maximal_suffix(needle, period, false),
                    reverse_maximal_suffix(needle, period, true),
                );
            TwoWay {
                crit_pos,
                crit_pos_back,
                period,
                byteset: byteset(&needle[..period]),
                long_period: false,
            }
        } else {
            TwoWay {
                crit_pos,
                crit_pos_back: crit_pos,
                period: max(crit_pos, needle.len() - crit_pos) + 1,
                byteset: byteset(needle),
                long_period: true,
            }
        }
    }

    fn may_contain(&self, byte: u8) -> bool {
        (self.byteset >> (byte & 63)) & 1 != 0
    }

    fn find(&self, haystack: &[u8], needle: &[u8]) -> Option<usize> {
        let n = needle.len();
        let mut position = 0;
        // How much of the needle's start is known to match at `position`.
        let mut memory = 0;
        'search: while position + n <= haystack.len() {
            if !self.may_contain(haystack[position + n - 1]) {
                position += n;
                memory = 0;
                continue;
            }
            let window = &haystack[position..position + n];
            for i in max(self.crit_pos, memory)..n {
                if needle[i] != window[i] {
                    position += i - self.crit_pos + 1;
                    memory = 0;
                    continue 'search;
                }
            }
            for i in (memory..self.crit_pos).rev() {
                if needle[i] != window[i] {
                    position += self.period;
                    memory = if self.long_period { 0 } else { n - self.period };
                    continue 'search;
                }
            }
            return Some(position);
        }
        None
    }

    fn rfind(&self, haystack: &[u8], needle: &[u8]) -> Option<usize> {
        let n = needle.len();
        let mut end = haystack.len();
        // Where the part of the needle's end known to match at `end` starts.
        let mut memory = n;
        'search: while end >= n {
            if !self.may_contain(haystack[end - n]) {
                end -= n;
                memory = n;
                continue;
            }
            let window = &haystack[end - n..end];
            for i in (0..min(self.crit_pos_back, memory)).rev() {
                if needle[i] != window[i] {
                    end -= self.crit_pos_back - i;
                    memory = n;
                    continue 'search;
                }
            }
            for i in self.crit_pos_back..memory {
                if needle[i] != window[i] {
                    end -= self.period;
                    memory = if self.long_period { n } else { self.period };
                    continue 'search;
                }
            }
            return Some(end - n);
        }
        None
    }
}

fn byteset(bytes: &[u8]) -> u64 {
    let mut set = 0;
    for byte in bytes {
        set |= 1 << (byte & 63);
    }
    set
}

/// Where the maximal suffix of `needle` starts, and its period, by
/// lexicographic order or its reverse.
fn maximal_suffix(needle: &[u8], reversed: bool) -> (usize, usize) {
    let (mut left, mut right, mut offset, mut period) = (0, 1, 0, 1);
    while right + offset < needle.len() {
        let (a, b) = (needle[right + offset], needle[left + offset]);
        if (a < b && !reversed) || (a > b && reversed) {
            right += offset + 1;
            offset = 0;
            period = right - left;
        } else if a != b {
            left = right;
            right += 1;
            offset = 0;
            period = 1;
        } else if offset + 1 == period {
            right += period;
            offset = 0;
        } else {
            offset += 1;
        }
    }
    (left, period)
}

/// Where, from the end, the maximal suffix of the reversed `needle` starts.
/// The search stops at the period already known.
fn reverse_maximal_suffix(needle: &[u8], known_period: usize, reversed: bool) -> usize {
    let (mut left, mut right, mut offset, mut period) = (0, 1, 0, 1);
    let n = needle.len();
    while right + offset < n {
        let (a, b) = (needle[n - (1 + right + offset)], needle[n - (1 + left + offset)]);
        if (a < b && !reversed) || (a > b && reversed) {
            right += offset + 1;
            offset = 0;
            period = right - left;
        } else if a != b {
            left = right;
            right += 1;
            offset = 0;
            period = 1;
        } else if offset + 1 == period {
            right += period;
            offset = 0;
        } else {
            offset += 1;
        }
        if period == known_period {
            break;
        }
    }
    left
}

/// What is left of a search: `haystack[rest]`, unless an empty needle has
/// matched at its end.
pub struct State<'a> {
    pub(super) haystack: &'a str,
    pub(super) rest: Range<usize>,
    pub(super) done: bool,
}

impl<'a> State<'a> {
    fn char_indices(&self) -> CharIndices<'a> {
        CharIndices {
            chars: Chars {
                bytes: self.haystack.as_bytes(),
                front: self.rest.start,
                back: self.rest.end,
            },
        }
    }

    /// rustc's `CharSearcher`.
    pub(super) fn fmt_char(&self, needle: char, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = [0; 4];
        let len = needle.encode_utf8(&mut bytes).len();
        f.debug_struct("CharSearcher")
            .field("haystack", &self.haystack)
            .field("finger", &self.rest.start)
            .field("finger_back", &self.rest.end)
            .field("needle", &needle)
            .field("utf8_size", &len)
            .field("utf8_encoded", &bytes)
            .finish()
    }

    /// rustc's `CharPredicateSearcher`.
    pub(super) fn fmt_predicate(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CharPredicateSearcher")
            .field("haystack", &self.haystack)
            .field("char_indices", &self.char_indices())
            .finish()
    }

    /// rustc's `CharArraySearcher` and its relatives, named `name`.
    pub(super) fn fmt_set(&self, name: &str, set: &[char], f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Inner<'a>(&'a [char], &'a State<'a>);
        impl fmt::Debug for Inner<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct("MultiCharEqSearcher")
                    .field("char_eq", &self.0)
                    .field("haystack", &self.1.haystack)
                    .field("char_indices", &self.1.char_indices())
                    .finish()
            }
        }
        f.debug_tuple(name).field(&Inner(set, self)).finish()
    }

    /// rustc's `StrSearcher`.
    pub(super) fn fmt_str(&self, needle: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Inner<'a>(&'a str, &'a State<'a>);
        impl fmt::Debug for Inner<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let Inner(needle, state) = self;
                let (position, end) = (state.rest.start, state.rest.end);
                match needle.as_bytes() {
                    [] => f.debug_tuple("Empty").field(&Empty(state)).finish(),
                    [b] => f.debug_tuple("Byte").field(&Byte(*b, position, end)).finish(),
                    bytes => f.debug_tuple("TwoWay").field(&Prepared(bytes, position, end)).finish(),
                }
            }
        }
        struct Empty<'a>(&'a State<'a>);
        impl fmt::Debug for Empty<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                // rustc moves past the character after a match when it
                // looks for the next one, not when it finds the match.
                let Range { start, end } = self.0.rest;
                let len = self.0.haystack.len();
                let bytes = self.0.haystack.as_bytes();
                let (front, back) = (start != 0 || self.0.done && end == len, end != len || self.0.done && start == 0);
                let position = if front && !self.0.done { decode_before(bytes, start).1 } else { start };
                let end = if back && !self.0.done { end + super::decode_at(bytes, end).1 } else { end };
                f.debug_struct("EmptyNeedle")
                    .field("position", &position)
                    .field("end", &end)
                    .field("is_match_fw", &!front)
                    .field("is_match_bw", &!back)
                    .field("is_finished", &false)
                    .finish()
            }
        }
        struct Byte(u8, usize, usize);
        impl fmt::Debug for Byte {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct("ByteNeedle")
                    .field("b", &self.0)
                    .field("position", &self.1)
                    .field("end", &self.2)
                    .finish()
            }
        }
        struct Prepared<'a>(&'a [u8], usize, usize);
        impl fmt::Debug for Prepared<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let needle = TwoWay::new(self.0);
                let (memory, memory_back) =
                    if needle.long_period { (usize::MAX, usize::MAX) } else { (0, self.0.len()) };
                f.debug_struct("TwoWaySearcher")
                    .field("crit_pos", &needle.crit_pos)
                    .field("crit_pos_back", &needle.crit_pos_back)
                    .field("period", &needle.period)
                    .field("byteset", &needle.byteset)
                    .field("position", &self.1)
                    .field("end", &self.2)
                    .field("memory", &memory)
                    .field("memory_back", &memory_back)
                    .finish()
            }
        }
        f.debug_struct("StrSearcher")
            .field("haystack", &self.haystack)
            .field("needle", &needle)
            .field("searcher", &Inner(needle, self))
            .finish()
    }
}
