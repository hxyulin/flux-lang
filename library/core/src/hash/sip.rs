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
    const COMPRESS: usize;
    const FINALIZE: usize;
    const MARKER: &'static str;
}

#[derive(Clone, Debug)]
struct Sip13Rounds;
#[derive(Clone, Debug)]
struct Sip24Rounds;

impl Sip for Sip13Rounds {
    const COMPRESS: usize = 1;
    const FINALIZE: usize = 3;
    const MARKER: &'static str = "core::hash::sip::Sip13Rounds";
}

impl Sip for Sip24Rounds {
    const COMPRESS: usize = 2;
    const FINALIZE: usize = 4;
    const MARKER: &'static str = "core::hash::sip::Sip24Rounds";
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
    fn round(&mut self) {
        self.v0 = self.v0.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(13) ^ self.v0;
        self.v0 = self.v0.rotate_left(32);
        self.v2 = self.v2.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(16) ^ self.v2;
        self.v0 = self.v0.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(21) ^ self.v0;
        self.v2 = self.v2.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(17) ^ self.v2;
        self.v2 = self.v2.rotate_left(32);
    }

    fn compress<S: Sip>(&mut self, word: u64) {
        self.v3 ^= word;
        for _ in 0..S::COMPRESS { self.round(); }
        self.v0 ^= word;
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
        self.length = self.length.wrapping_add(bytes.len());
        for &byte in bytes {
            self.tail |= (byte as u64) << (self.ntail * 8);
            self.ntail += 1;
            if self.ntail == 8 {
                self.state.compress::<S>(self.tail);
                self.tail = 0;
                self.ntail = 0;
            }
        }
    }

    fn finish(&self) -> u64 {
        let mut state = self.state;
        state.compress::<S>(self.tail | ((self.length as u64 & 0xff) << 56));
        state.v2 ^= 0xff;
        for _ in 0..S::FINALIZE { state.round(); }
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
    fn finish(&self) -> u64 { self.hasher.finish() }
}
