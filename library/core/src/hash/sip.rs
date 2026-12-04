//! Streaming SipHash with the standard 1-3 and 2-4 round schedules.
use super::Hasher as WriteHash;
use crate::marker::PhantomData;

/// SipHash-2-4 with caller-selected keys.
#[deprecated(note = "use std::hash::DefaultHasher instead")]
#[derive(Clone, Debug)]
pub struct SipHasher(SipHasher24);

#[derive(Clone, Debug)]
struct SipHasher24 {
    hasher: Hasher<Sip24Rounds>,
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct SipHasher13 {
    hasher: Hasher<Sip13Rounds>,
}

trait Sip {
    const MARKER: &'static str;
    fn compress(state: State) -> State;
    fn finalize(state: State) -> State;
}

#[derive(Clone, Debug)]
struct Sip13Rounds;
#[derive(Clone, Debug)]
struct Sip24Rounds;

impl Sip for Sip13Rounds {
    const MARKER: &'static str = "core::hash::sip::Sip13Rounds";
    #[inline(always)]
    fn compress(state: State) -> State { state.round() }
    #[inline(always)]
    fn finalize(state: State) -> State { state.round().round().round() }
}

impl Sip for Sip24Rounds {
    const MARKER: &'static str = "core::hash::sip::Sip24Rounds";
    #[inline(always)]
    fn compress(state: State) -> State { state.round().round() }
    #[inline(always)]
    fn finalize(state: State) -> State { state.round().round().round().round() }
}

#[derive(Clone)]
struct Hasher<S> {
    k0: u64,
    k1: u64,
    length: usize,
    state: State,
    tail: u64,
    ntail: usize,
    _marker: PhantomData<S>,
}

impl<S: Sip> crate::fmt::Debug for Hasher<S> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("Hasher")
            .field("k0", &self.k0)
            .field("k1", &self.k1)
            .field("length", &self.length)
            .field("state", &self.state)
            .field("tail", &self.tail)
            .field("ntail", &self.ntail)
            .field("_marker", &format_args!("PhantomData<{}>", S::MARKER))
            .finish()
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct State {
    v0: u64,
    v2: u64,
    v1: u64,
    v3: u64,
}

impl State {
    #[inline(always)]
    fn round(self) -> State {
        let State { mut v0, mut v2, mut v1, mut v3 } = self;
        v0 = v0.wrapping_add(v1);
        v1 = v1.rotate_left(13) ^ v0;
        v0 = v0.rotate_left(32);
        v2 = v2.wrapping_add(v3);
        v3 = v3.rotate_left(16) ^ v2;
        v0 = v0.wrapping_add(v3);
        v3 = v3.rotate_left(21) ^ v0;
        v2 = v2.wrapping_add(v1);
        v1 = v1.rotate_left(17) ^ v2;
        v2 = v2.rotate_left(32);
        State { v0, v2, v1, v3 }
    }

    #[inline(always)]
    fn compress<S: Sip>(mut self, word: u64) -> State {
        self.v3 ^= word;
        let mut state = S::compress(self);
        state.v0 ^= word;
        state
    }
}

impl<S: Sip> Hasher<S> {
    const fn new_with_keys(k0: u64, k1: u64) -> Self {
        Self {
            k0,
            k1,
            length: 0,
            state: State {
                v0: k0 ^ 0x736f6d6570736575,
                v1: k1 ^ 0x646f72616e646f6d,
                v2: k0 ^ 0x6c7967656e657261,
                v3: k1 ^ 0x7465646279746573,
            },
            tail: 0,
            ntail: 0,
            _marker: PhantomData,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut bytes = bytes;
        while let Some((word, rest)) = bytes.split_first_chunk::<8>() {
            self.write_word(u64::from_le_bytes(*word), 8);
            bytes = rest;
        }
        if !bytes.is_empty() {
            let mut word = 0;
            for (i, &byte) in bytes.iter().enumerate() {
                word |= (byte as u64) << (i * 8);
            }
            self.write_word(word, bytes.len());
        }
    }

    /// Writes the `size` low bytes of `word`, whose others are zero.
    #[inline(always)]
    fn write_word(&mut self, word: u64, size: usize) {
        self.length = self.length.wrapping_add(size);
        if size == 8 && self.ntail == 0 {
            self.state = self.state.compress::<S>(word);
            return;
        }
        let filled = self.ntail * 8;
        self.tail |= word << filled;
        self.ntail += size;
        if self.ntail >= 8 {
            self.state = self.state.compress::<S>(self.tail);
            self.ntail -= 8;
            // `filled` is not 0, or `size` would be 8.
            self.tail = word >> (64 - filled);
        }
    }

    fn finish(&self) -> u64 {
        let last = self.tail | ((self.length as u64 & 0xff) << 56);
        let mut state = self.state.compress::<S>(last);
        state.v2 ^= 0xff;
        let state = S::finalize(state);
        state.v0 ^ state.v1 ^ state.v2 ^ state.v3
    }
}

impl SipHasher {
    /// Uses zero for both keys.
    pub fn new() -> Self { Self::new_with_keys(0, 0) }

    /// Uses the supplied pair of keys.
    pub fn new_with_keys(key0: u64, key1: u64) -> Self {
        Self(SipHasher24 { hasher: Hasher::new_with_keys(key0, key1) })
    }
}

impl Default for SipHasher {
    fn default() -> Self { Self::new() }
}

impl WriteHash for SipHasher {
    fn write(&mut self, bytes: &[u8]) { self.0.hasher.write(bytes); }
    #[inline]
    fn write_u8(&mut self, i: u8) { self.0.hasher.write_word(i as u64, 1); }
    #[inline]
    fn write_u16(&mut self, i: u16) { self.0.hasher.write_word(i.to_le() as u64, 2); }
    #[inline]
    fn write_u32(&mut self, i: u32) { self.0.hasher.write_word(i.to_le() as u64, 4); }
    #[inline]
    fn write_u64(&mut self, i: u64) { self.0.hasher.write_word(i.to_le(), 8); }
    #[inline]
    fn write_usize(&mut self, i: usize) { self.write_u64(i as u64); }
    fn finish(&self) -> u64 { self.0.hasher.finish() }
}

impl SipHasher13 {
    pub const fn new_with_keys(key0: u64, key1: u64) -> Self {
        Self { hasher: Hasher::new_with_keys(key0, key1) }
    }
}

impl Default for SipHasher13 {
    fn default() -> Self { Self::new_with_keys(0, 0) }
}

impl WriteHash for SipHasher13 {
    fn write(&mut self, bytes: &[u8]) { self.hasher.write(bytes); }
    #[inline]
    fn write_u8(&mut self, i: u8) { self.hasher.write_word(i as u64, 1); }
    #[inline]
    fn write_u16(&mut self, i: u16) { self.hasher.write_word(i.to_le() as u64, 2); }
    #[inline]
    fn write_u32(&mut self, i: u32) { self.hasher.write_word(i.to_le() as u64, 4); }
    #[inline]
    fn write_u64(&mut self, i: u64) { self.hasher.write_word(i.to_le(), 8); }
    #[inline]
    fn write_usize(&mut self, i: usize) { self.write_u64(i as u64); }
    fn finish(&self) -> u64 { self.hasher.finish() }
}
