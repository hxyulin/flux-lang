//! `char`'s constants and methods, and its conversions.
//!
//! ASCII and Unicode properties, escaping, UTF-16 decoding and UTF-8 lengths.
//! A `char` is held as its Unicode scalar `u32` value.

use crate::convert::From;
use crate::iter::Step;
use crate::option::Option::{self, None, Some};

mod case;
pub use self::case::{ToLowercase, ToUppercase};

/// The highest Unicode scalar value. Prefer the associated constant `char::MAX`.
#[deprecated(note = "use the char::MAX associated constant instead")]
pub const MAX: char = '\u{10ffff}';

pub const UNICODE_VERSION: (u8, u8, u8) = crate::char_properties::UNICODE_VERSION;
pub const REPLACEMENT_CHARACTER: char = '\u{fffd}';

/// Decodes UTF-16, reporting each unpaired surrogate without losing the
/// following code unit.
pub fn decode_utf16<I: IntoIterator<Item = u16>>(iter: I) -> DecodeUtf16<I::IntoIter> {
    DecodeUtf16 { iter: iter.into_iter(), buf: None }
}

#[derive(Clone, Debug)]
pub struct DecodeUtf16<I: Iterator<Item = u16>> {
    iter: I,
    buf: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeUtf16Error { code: u16 }

impl DecodeUtf16Error {
    pub fn unpaired_surrogate(&self) -> u16 { self.code }
}
impl crate::fmt::Display for DecodeUtf16Error {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::write!(f, "unpaired surrogate found: {:x}", self.code)
    }
}
impl crate::error::Error for DecodeUtf16Error {}

impl<I: Iterator<Item = u16>> Iterator for DecodeUtf16<I> {
    type Item = Result<char, DecodeUtf16Error>;
    fn next(&mut self) -> Option<Self::Item> {
        let first = match self.buf.take() {
            Some(value) => value,
            None => self.iter.next()?,
        };
        if first < 0xd800 || first > 0xdfff {
            // SAFETY: a non-surrogate u16 is a Unicode scalar value.
            return Some(Ok(unsafe { char::from_u32_unchecked(first as u32) }));
        }
        if first >= 0xdc00 { return Some(Err(DecodeUtf16Error { code: first })); }
        match self.iter.next() {
            Some(second) if second >= 0xdc00 && second <= 0xdfff => {
                let scalar = 0x10000 + (((first & 0x3ff) as u32) << 10) + (second & 0x3ff) as u32;
                // SAFETY: a high/low surrogate pair encodes 0x10000..=0x10ffff.
                Some(Ok(unsafe { char::from_u32_unchecked(scalar) }))
            }
            following => {
                self.buf = following;
                Some(Err(DecodeUtf16Error { code: first }))
            }
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let (low, high) = self.iter.size_hint();
        let (low_buf, high_buf) = match self.buf {
            None => (0, 0),
            Some(value) if value < 0xd800 || value > 0xdfff => (1, 1),
            Some(_) if high == Some(0) => (1, 1),
            Some(_) => (0, 1),
        };
        (low / 2 + low % 2 + low_buf, high.and_then(|n| n.checked_add(high_buf)))
    }
}
impl<I: Iterator<Item = u16> + crate::iter::FusedIterator> crate::iter::FusedIterator for DecodeUtf16<I> {}

/// The `char` for a digit `num` in `radix`, if it is one: `char::from_digit`.
pub const fn from_digit(num: u32, radix: u32) -> Option<char> {
    char::from_digit(num, radix)
}

/// The `char` whose value is `i`, if there is one: `char::from_u32`.
pub const fn from_u32(i: u32) -> Option<char> {
    char::from_u32(i)
}

/// The `char` whose value is `i`, which must be one:
/// `char::from_u32_unchecked`.
pub const unsafe fn from_u32_unchecked(i: u32) -> char {
    unsafe { char::from_u32_unchecked(i) }
}

impl char {
    pub const UNICODE_VERSION: (u8, u8, u8) = crate::char_properties::UNICODE_VERSION;
    /// Whether this scalar is a Unicode control character.
    pub const fn is_control(self)->bool {
        let value=self as u32;
        value<=0x1f || (value>=0x7f && value<=0x9f)
    }

    pub const fn is_lowercase(self) -> bool {
        match self {
            'a'..='z' => true,
            c => c > '\x7f' && crate::char_properties::has_case_property(c, 4),
        }
    }
    pub const fn is_uppercase(self) -> bool {
        match self {
            'A'..='Z' => true,
            c => c > '\x7f' && crate::char_properties::has_case_property(c, 8),
        }
    }
    pub fn to_lowercase(self) -> ToLowercase { case::lower(self) }
    pub fn to_uppercase(self) -> ToUppercase { case::upper(self) }
    pub fn is_alphabetic(self) -> bool {
        match self {
            'a'..='z' | 'A'..='Z' => true,
            c => c > '\x7f' && crate::char_properties::has_property(c, 1),
        }
    }
    pub fn is_alphanumeric(self) -> bool {
        match self {
            'a'..='z' | 'A'..='Z' | '0'..='9' => true,
            c => c > '\x7f' && crate::char_properties::has_property(c, 2),
        }
    }
    /// Decodes UTF-16, reporting each unpaired surrogate.
    pub fn decode_utf16<I: IntoIterator<Item = u16>>(iter: I) -> DecodeUtf16<I::IntoIter> { decode_utf16(iter) }
    /// Whether the character has the Unicode general category Nd, Nl or No.
    pub fn is_numeric(self) -> bool {
        match self {
            '0'..='9' => true,
            c => c > '\x7f' && crate::char_properties::has_property(c, 16),
        }
    }
    pub fn escape_debug(self) -> EscapeDebug {
        let escape = crate::fmt::escape_debug(self, true, true);
        let inner = match escape {
            Some(crate::fmt::Escape::Unicode(_)) => self.escape_default(),
            Some(crate::fmt::Escape::Backslash(value)) => {
                let mut chars = ['\0'; 10]; chars[0] = '\\'; chars[1] = value;
                EscapeDefault { chars, front: 0, back: 2 }
            }
            None => return EscapeDebug::literal(self),
        };
        EscapeDebug { inner, literal: None }
    }
    pub fn escape_default(self) -> EscapeDefault {
        let mut chars = ['\0'; 10];
        let short = match self {
            '\t' => 't', '\r' => 'r', '\n' => 'n',
            '\\' => '\\', '\'' => '\'', '"' => '"', _ => '\0',
        };
        let back = if short != '\0' {
            chars[0] = '\\'; chars[1] = short; 2
        } else if self >= ' ' && self <= '~' {
            chars[0] = self; 1
        } else {
            return unicode_escape(self);
        };
        EscapeDefault { chars, front: 0, back }
    }

    /// Escapes this character as its hexadecimal Unicode code point.
    pub fn escape_unicode(self) -> EscapeUnicode {
        EscapeUnicode(unicode_escape(self))
    }
    /// The highest code point.
    pub const MAX: char = '\u{10FFFF}';
    /// The lowest code point.
    pub const MIN: char = '\0';
    /// The most UTF-8 bytes needed to encode a character.
    pub const MAX_LEN_UTF8: usize = 4;
    /// The most UTF-16 code units needed to encode a character.
    pub const MAX_LEN_UTF16: usize = 2;
    /// `U+FFFD`, which decoding puts in place of what is not UTF-8.
    pub const REPLACEMENT_CHARACTER: char = '\u{FFFD}';

    /// The `char` whose value is `i`, if there is one: not past
    /// `char::MAX`, nor a surrogate (`0xD800..=0xDFFF`).
    pub const fn from_u32(i: u32) -> Option<char> {
        if i > 0x10FFFF || (i >= 0xD800 && i <= 0xDFFF) {
            None
        } else {
            Some(unsafe { char::from_u32_unchecked(i) })
        }
    }

    /// The `char` whose value is `i`, which must be one.
    pub const unsafe fn from_u32_unchecked(i: u32) -> char {
        // A `char` is held as its `u32` value.
        unsafe { *(&i as *const u32 as *const char) }
    }

    /// The `char` for a digit `num` in `radix`, lowercase past 9, if
    /// `num` is less than `radix`. Panics if `radix` is not between 2
    /// and 36.
    #[track_caller]
    pub const fn from_digit(num: u32, radix: u32) -> Option<char> {
        if radix < 2 || radix > 36 {
            crate::panicking::panic("from_digit: radix is too high (maximum 36)");
        }
        if num < radix {
            let num = num as u8;
            if num < 10 { Some((b'0' + num) as char) } else { Some((b'a' + num - 10) as char) }
        } else {
            None
        }
    }

    /// The value of the digit in `radix`, if the `char` is one: `0` to
    /// `9`, then `a` to `z` or `A` to `Z`. Panics if `radix` is not
    /// between 2 and 36.
    pub const fn to_digit(self, radix: u32) -> Option<u32> {
        if radix < 2 || radix > 36 {
            crate::panicking::panic(
                "to_digit: invalid radix -- radix must be in the range 2 to 36 inclusive",
            );
        }
        let mut digit = (self as u32).wrapping_sub('0' as u32);
        if radix > 10 && digit >= 10 {
            // Setting bit 5 makes ASCII letters lowercase.
            let letter = ((self as u32) | 0x20).wrapping_sub('a' as u32);
            digit = if letter > u32::MAX - 10 { u32::MAX } else { letter + 10 };
        }
        if digit < radix { Some(digit) } else { None }
    }

    /// Whether the `char` is a digit in `radix`.
    pub const fn is_digit(self, radix: u32) -> bool {
        self.to_digit(radix).is_some()
    }

    /// How many bytes UTF-8 takes for the `char`: 1 to 4.
    pub const fn len_utf8(self) -> usize {
        let code = self as u32;
        if code < 0x80 {
            1
        } else if code < 0x800 {
            2
        } else if code < 0x10000 {
            3
        } else {
            4
        }
    }

    /// Writes the `char`'s UTF-8 bytes at the start of `dst`, which must
    /// be long enough (or this panics), and gives them as a `str`.
    #[inline(always)]
    #[track_caller]
    pub const fn encode_utf8(self, dst: &mut [u8]) -> &mut str {
        // Check short buffers before writing any bytes. A four-byte
        // buffer holds every scalar, so it needs no separate width check.
        if dst.len() < 4 && dst.len() < self.len_utf8() {
            crate::panicking::panic("encode_utf8: buffer too small")
        }
        let code = self as u32;
        let len = if code < 0x80 {
            dst[0] = code as u8;
            1
        } else if code < 0x800 {
            dst[0] = 0xC0 | (code >> 6) as u8;
            dst[1] = 0x80 | (code & 0x3F) as u8;
            2
        } else if code < 0x10000 {
            dst[0] = 0xE0 | (code >> 12) as u8;
            dst[1] = 0x80 | ((code >> 6) & 0x3F) as u8;
            dst[2] = 0x80 | (code & 0x3F) as u8;
            3
        } else {
            dst[0] = 0xF0 | (code >> 18) as u8;
            dst[1] = 0x80 | ((code >> 12) & 0x3F) as u8;
            dst[2] = 0x80 | ((code >> 6) & 0x3F) as u8;
            dst[3] = 0x80 | (code & 0x3F) as u8;
            4
        };
        // SAFETY: the initialized prefix contains the encoded character.
        unsafe { crate::str::from_utf8_unchecked_mut(dst.split_at_mut(len).0) }
    }

    /// How many `u16`s UTF-16 takes for the `char`: 1 or 2.
    pub const fn len_utf16(self) -> usize {
        if (self as u32) < 0x10000 { 1 } else { 2 }
    }

    /// Writes the character as UTF-16 and returns the initialized prefix.
    ///
    /// # Panics
    ///
    /// Panics if `dst` is shorter than `self.len_utf16()`.
    #[track_caller]
    pub const fn encode_utf16(self, dst: &mut [u16]) -> &mut [u16] {
        let len = self.len_utf16();
        let dst = dst as *mut [u16];
        if dst.len() < len {
            crate::panicking::panic("encode_utf16: buffer too small")
        }
        // SAFETY: the checked prefix is within the exclusive input slice.
        let dst = unsafe { crate::slice::from_raw_parts_mut(dst.cast::<u16>(), len) };
        let (first, second) = self.utf16_units();
        dst[0] = first;
        if len == 2 {
            dst[1] = second;
        }
        dst
    }

    /// Encodes one scalar. Zero in the second slot means it takes one unit.
    pub(crate) const fn utf16_units(self) -> (u16, u16) {
        let code = self as u32;
        if code < 0x10000 {
            (code as u16, 0)
        } else {
            let code = code - 0x10000;
            (0xD800 | (code >> 10) as u16, 0xDC00 | (code & 0x3FF) as u16)
        }
    }

    /// Whether the `char` has Unicode's `White_Space` property.
    #[inline]
    pub const fn is_whitespace(self) -> bool {
        if (self as u32) < 0x80 {
            return self == ' ' || (self as u32).wrapping_sub(9) < 5;
        }
        match self {
            '\u{85}' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
            | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => true,
            _ => false,
        }
    }

    /// Whether the `char` is ASCII: below 128.
    pub const fn is_ascii(&self) -> bool {
        (*self as u32) < 128
    }

    /// `A` to `Z` and `a` to `z`.
    pub const fn is_ascii_alphabetic(&self) -> bool {
        match *self {
            'A'..='Z' | 'a'..='z' => true,
            _ => false,
        }
    }

    /// `A` to `Z`.
    pub const fn is_ascii_uppercase(&self) -> bool {
        match *self {
            'A'..='Z' => true,
            _ => false,
        }
    }

    /// `a` to `z`.
    pub const fn is_ascii_lowercase(&self) -> bool {
        match *self {
            'a'..='z' => true,
            _ => false,
        }
    }

    /// `0` to `9`, `A` to `Z` and `a` to `z`.
    pub const fn is_ascii_alphanumeric(&self) -> bool {
        match *self {
            '0'..='9' | 'A'..='Z' | 'a'..='z' => true,
            _ => false,
        }
    }

    /// `0` to `9`.
    pub const fn is_ascii_digit(&self) -> bool {
        match *self {
            '0'..='9' => true,
            _ => false,
        }
    }

    /// `0` to `9`, `A` to `F` and `a` to `f`.
    pub const fn is_ascii_hexdigit(&self) -> bool {
        match *self {
            '0'..='9' | 'A'..='F' | 'a'..='f' => true,
            _ => false,
        }
    }

    /// The printable characters other than letters, digits and space.
    pub const fn is_ascii_punctuation(&self) -> bool {
        match *self {
            '!'..='/' | ':'..='@' | '['..='`' | '{'..='~' => true,
            _ => false,
        }
    }

    /// The printable characters other than space: `!` to `~`.
    pub const fn is_ascii_graphic(&self) -> bool {
        match *self {
            '!'..='~' => true,
            _ => false,
        }
    }

    /// Space, tab, line feed, form feed and carriage return.
    pub const fn is_ascii_whitespace(&self) -> bool {
        match *self {
            '\t' | '\n' | '\x0C' | '\r' | ' ' => true,
            _ => false,
        }
    }

    /// The control characters: below space, and delete.
    pub const fn is_ascii_control(&self) -> bool {
        match *self {
            '\0'..='\x1F' | '\x7F' => true,
            _ => false,
        }
    }

    /// The `char`, with `a` to `z` made `A` to `Z`.
    pub const fn to_ascii_uppercase(&self) -> char {
        let lower = (*self >= 'a') & (*self <= 'z');
        // SAFETY: the value changes only from one ASCII letter to another.
        unsafe { crate::mem::transmute::<u32, char>(*self as u32 ^ (lower as u32) << 5) }
    }

    /// The `char`, with `A` to `Z` made `a` to `z`.
    pub const fn to_ascii_lowercase(&self) -> char {
        let upper = (*self >= 'A') & (*self <= 'Z');
        // SAFETY: the value changes only from one ASCII letter to another.
        unsafe { crate::mem::transmute::<u32, char>(*self as u32 | (upper as u32) << 5) }
    }

    /// Whether the `char`s are equal ignoring ASCII case.
    pub const fn eq_ignore_ascii_case(&self, other: &char) -> bool {
        self.to_ascii_lowercase() == other.to_ascii_lowercase()
    }

    /// Makes `a` to `z` into `A` to `Z`, in place.
    pub const fn make_ascii_uppercase(&mut self) {
        *self = self.to_ascii_uppercase();
    }

    /// Makes `A` to `Z` into `a` to `z`, in place.
    pub const fn make_ascii_lowercase(&mut self) {
        *self = self.to_ascii_lowercase();
    }
}

#[derive(Clone)]
pub struct EscapeDefault { chars: [char; 10], front: usize, back: usize }

fn unicode_escape(character: char) -> EscapeDefault {
    let mut chars = ['\0'; 10];
    chars[0] = '\\';
    chars[1] = 'u';
    chars[2] = '{';
    let mut value = character as u32;
    let mut reversed = ['\0'; 6];
    let mut digits = 0;
    loop {
        reversed[digits] = b"0123456789abcdef"[(value & 15) as usize] as char;
        digits += 1;
        value >>= 4;
        if value == 0 { break; }
    }
    let mut index = 0;
    while index < digits {
        chars[3 + index] = reversed[digits - 1 - index];
        index += 1;
    }
    chars[3 + digits] = '}';
    EscapeDefault { chars, front: 0, back: 4 + digits }
}

/// A character's Unicode escape.
#[derive(Clone)]
pub struct EscapeUnicode(EscapeDefault);

impl Iterator for EscapeUnicode {
    type Item = char;

    fn next(&mut self) -> Option<char> { self.0.next() }

    fn size_hint(&self) -> (usize, Option<usize>) { self.0.size_hint() }
}

impl crate::iter::ExactSizeIterator for EscapeUnicode {}
impl crate::iter::FusedIterator for EscapeUnicode {}

impl crate::fmt::Display for EscapeUnicode {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Display::fmt(&self.0, f)
    }
}

#[derive(Clone)]
pub struct EscapeDebug { inner: EscapeDefault, literal: Option<char> }
impl EscapeDebug {
    /// The character itself, unescaped.
    pub(crate) fn literal(c: char) -> EscapeDebug {
        let mut chars = ['\0'; 10]; chars[0] = c;
        EscapeDebug { inner: EscapeDefault { chars, front: 0, back: 1 }, literal: Some(c) }
    }
}
impl Iterator for EscapeDebug {
    type Item = char;
    fn next(&mut self) -> Option<char> { self.inner.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl crate::iter::ExactSizeIterator for EscapeDebug {}
impl crate::iter::FusedIterator for EscapeDebug {}
impl crate::fmt::Display for EscapeDebug {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        match self.literal {
            Some(value) => crate::fmt::Display::fmt(&value, f),
            None => crate::fmt::Display::fmt(&self.inner, f),
        }
    }
}
impl Iterator for EscapeDefault {
    type Item = char;
    fn next(&mut self) -> Option<char> {
        if self.front == self.back { None } else { let value = self.chars[self.front]; self.front += 1; Some(value) }
    }
    fn size_hint(&self) -> (usize, Option<usize>) { let len = self.back - self.front; (len, Some(len)) }
}
impl crate::iter::ExactSizeIterator for EscapeDefault {}
impl crate::iter::FusedIterator for EscapeDefault {}
impl crate::fmt::Display for EscapeDefault {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        for value in self.clone() { crate::write!(f, "{}", value)?; } Ok(())
    }
}

struct EscapeIterDebug<'a, T>(&'a T);

impl<T: crate::fmt::Display> crate::fmt::Debug for EscapeIterDebug<'_, T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_tuple("EscapeIterInner").field(&format_args!("'{}'", self.0)).finish()
    }
}

impl crate::fmt::Debug for EscapeDefault {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_tuple("EscapeDefault").field(&EscapeIterDebug(self)).finish()
    }
}

impl crate::fmt::Debug for EscapeUnicode {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_tuple("EscapeUnicode").field(&EscapeIterDebug(&self.0)).finish()
    }
}

impl crate::fmt::Debug for EscapeDebug {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_tuple("EscapeDebug").field(&EscapeIterDebug(self)).finish()
    }
}

/// Why a `u32` is not a `char`: what `char::try_from` gives for a
/// surrogate or a value past `char::MAX`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct CharTryFromError(pub(crate) ());

/// Why a `char` is not a `u8` or `u16`: it is past its range.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TryFromCharError(pub(crate) ());

impl crate::fmt::Display for CharTryFromError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.pad("converted integer out of range for `char`")
    }
}

impl crate::fmt::Display for TryFromCharError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.pad("unicode code point out of range")
    }
}

impl crate::error::Error for CharTryFromError {}
impl crate::error::Error for TryFromCharError {}

impl From<u8> for char {
    fn from(byte: u8) -> char {
        byte as char
    }
}

impl From<char> for u32 {
    fn from(c: char) -> u32 {
        c as u32
    }
}

impl From<char> for u64 {
    fn from(c: char) -> u64 {
        c as u64
    }
}

impl From<char> for u128 {
    fn from(c: char) -> u128 {
        c as u128
    }
}

/// `'a'..='z'` iterates, skipping the surrogates.
impl Step for char {
    fn forward_one(self) -> char {
        let next = match self as u32 {
            0xD7FF => 0xE000,
            0x10FFFF => panic!("overflow in `Step::forward`"),
            code => code + 1,
        };
        unsafe { char::from_u32_unchecked(next) }
    }

    fn backward_one(self) -> char {
        let before = match self as u32 {
            0xE000 => 0xD7FF,
            code => code.wrapping_sub(1),
        };
        unsafe { char::from_u32_unchecked(before) }
    }

    /// The characters between, without the surrogates' gap.
    fn steps_between(start: &char, end: &char) -> (usize, Option<usize>) {
        let (start, end) = (*start as u32, *end as u32);
        if start <= end {
            let mut count = end - start;
            if start < 0xD800 && 0xE000 <= end {
                count -= 0x800;
            }
            (count as usize, Some(count as usize))
        } else {
            (0, None)
        }
    }

    fn __forward_unchecked(self, n: usize) -> char {
        // An open range may step past the last character.
        if n > 0x10FFFF {
            panic!("overflow in `Step::forward`");
        }
        let mut code = self as u32 + n as u32;
        if (self as u32) < 0xD800 && 0xD800 <= code {
            code += 0x800;
        }
        char::from_u32(code).expect("overflow in `Step::forward`")
    }

    fn __backward_unchecked(self, n: usize) -> char {
        let mut code = (self as u32).wrapping_sub(n as u32);
        if 0xE000 <= self as u32 && code < 0xE000 {
            code = code.wrapping_sub(0x800);
        }
        // SAFETY: the caller knows that there are `n` characters before.
        unsafe { char::from_u32_unchecked(code) }
    }
}

/// Why parsing a `char` failed: the string was empty or held several characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseCharError { kind: CharErrorKind }
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum CharErrorKind { EmptyString, TooManyChars }
impl crate::fmt::Display for ParseCharError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.pad(match self.kind {
            CharErrorKind::EmptyString => "cannot parse char from empty string",
            CharErrorKind::TooManyChars => "too many characters in string",
        })
    }
}
impl crate::error::Error for ParseCharError {}
impl crate::str::FromStr for char {
    type Err = ParseCharError;
    fn from_str(s: &str) -> Result<char, ParseCharError> {
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (None, _) => Err(ParseCharError { kind: CharErrorKind::EmptyString }),
            (Some(c), None) => Ok(c),
            _ => Err(ParseCharError { kind: CharErrorKind::TooManyChars }),
        }
    }
}
