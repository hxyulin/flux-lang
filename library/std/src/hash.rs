//! Hash traits, keyed randomized builders and the default streaming hasher.
pub use core::hash::*;

/// A keyed builder. Clones retain their keys. As in Rust's std, each thread
/// draws entropy once and gives each new builder the next first key.
#[derive(Clone)]
pub struct RandomState { keys: [u64; 2] }

thread_local! {
    static KEYS: core::cell::Cell<[u64; 2]> = core::cell::Cell::new(RandomState::entropy());
}

impl RandomState {
    pub fn new() -> Self {
        KEYS.with(|keys| {
            let [k0, k1] = keys.get();
            keys.set([k0.wrapping_add(1), k1]);
            Self { keys: [k0, k1] }
        })
    }

    /// Starts this thread's builders from `keys` instead of the system's
    /// entropy. A procedural macro host does this before it serves, so that
    /// a macro whose output follows a map's iteration order gives the same
    /// output in every process. The compiler relies on it to reuse replies.
    #[doc(hidden)]
    pub fn __flux_seed_thread(keys: [u64; 2]) {
        KEYS.with(|slot| slot.set(keys));
    }

    /// Stays a function of its own: the compiler finds it by name when it
    /// works out what a macro host can reach.
    #[inline(never)]
    fn entropy() -> [u64; 2] {
        unsafe extern "C" {
            fn getentropy(buffer: *mut core::ffi::c_void, length: usize) -> i32;
        }
        let mut keys = [0u64; 2];
        // SAFETY: the buffer spans sixteen initialized writable bytes, below
        // getentropy's 256-byte limit. The OS fills every byte on success.
        if unsafe { getentropy(keys.as_mut_ptr() as *mut core::ffi::c_void, 16) } != 0 {
            core::panicking::abort_now();
        }
        keys
    }
}
impl Default for RandomState {
    fn default() -> Self { Self::new() }
}
impl BuildHasher for RandomState {
    type Hasher = DefaultHasher;
    fn build_hasher(&self) -> DefaultHasher { DefaultHasher::with_keys(self.keys[0], self.keys[1]) }
}
impl core::fmt::Debug for RandomState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str("RandomState { .. }") }
}

/// SipHash-1-3. The algorithm is an implementation detail of this library.
#[derive(Clone, Debug)]
pub struct DefaultHasher(core::hash::SipHasher13);

impl DefaultHasher {
    pub fn new() -> Self { Self::with_keys(0, 0) }

    fn with_keys(k0: u64, k1: u64) -> Self {
        Self(core::hash::SipHasher13::new_with_keys(k0, k1))
    }
}

impl Default for DefaultHasher {
    fn default() -> Self { Self::new() }
}

impl Hasher for DefaultHasher {
    fn write(&mut self, bytes: &[u8]) { self.0.write(bytes); }
    #[inline]
    fn write_u8(&mut self, i: u8) { self.0.write_u8(i); }
    #[inline]
    fn write_u16(&mut self, i: u16) { self.0.write_u16(i); }
    #[inline]
    fn write_u32(&mut self, i: u32) { self.0.write_u32(i); }
    #[inline]
    fn write_u64(&mut self, i: u64) { self.0.write_u64(i); }
    #[inline]
    fn write_usize(&mut self, i: usize) { self.0.write_usize(i); }
    fn finish(&self) -> u64 { self.0.finish() }
}
