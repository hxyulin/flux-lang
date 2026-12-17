//! The SHA-1, SHA-256 and SHA-512 instructions.
use super::*;

/// An instruction that replaces its first operand.
macro_rules! hash_update {
    ($(#[$doc:meta])* $name:ident, $feature:literal, $state:ty, $($input:ident: $type:ty),+; $op:literal) => {
        $(#[$doc])*
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name(mut state: $state, $($input: $type),+) -> $state {
            // SAFETY: the instruction updates only its first register.
            unsafe {
                crate::arch::asm!($op, inout(vreg) state, $(in(vreg) $input),+,
                                  options(pure, nomem, nostack, preserves_flags));
            }
            state
        }
    };
}

/// The same for instructions that the assembler has no name for: the encoding
/// names v0, v1 and v2 in order.
macro_rules! hash_update_encoded {
    ($(#[$doc:meta])* $name:ident, $feature:literal, $state:ty, $($input:ident: $type:ty = $register:tt),+; $op:literal) => {
        $(#[$doc])*
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name(mut state: $state, $($input: $type),+) -> $state {
            // SAFETY: the instruction updates only v0.
            unsafe {
                crate::arch::asm!($op, inout("v0") state, $(in($register) $input),+,
                                  options(pure, nomem, nostack, preserves_flags));
            }
            state
        }
    };
}

/// Produces the next SHA-1 e value after four rounds.
#[inline]
#[target_feature(enable = "sha2")]
pub fn vsha1h_u32(value: u32) -> u32 {
    value.rotate_right(2)
}

hash_update!(
    /// Runs four SHA-1 rounds using the choose function.
    vsha1cq_u32, "sha2", uint32x4_t, e: u32, words: uint32x4_t;
    "sha1c {0:q}, {1:s}, {2:v}.4s"
);
hash_update!(
    /// Runs four SHA-1 rounds using the parity function.
    vsha1pq_u32, "sha2", uint32x4_t, e: u32, words: uint32x4_t;
    "sha1p {0:q}, {1:s}, {2:v}.4s"
);
hash_update!(
    /// Runs four SHA-1 rounds using the majority function.
    vsha1mq_u32, "sha2", uint32x4_t, e: u32, words: uint32x4_t;
    "sha1m {0:q}, {1:s}, {2:v}.4s"
);
hash_update!(
    /// Combines the first three vectors of SHA-1 message words.
    vsha1su0q_u32, "sha2", uint32x4_t, b: uint32x4_t, c: uint32x4_t;
    "sha1su0 {0:v}.4s, {1:v}.4s, {2:v}.4s"
);
hash_update!(
    /// Combines the last vector and rotates the next four message words.
    vsha1su1q_u32, "sha2", uint32x4_t, last: uint32x4_t;
    "sha1su1 {0:v}.4s, {1:v}.4s"
);

hash_update!(
    /// Runs four SHA-256 rounds, returning the updated a/b/c/d lanes.
    vsha256hq_u32, "sha2", uint32x4_t, efgh: uint32x4_t, wk: uint32x4_t;
    "sha256h {0:q}, {1:q}, {2:v}.4s"
);
hash_update!(
    /// Runs four SHA-256 rounds, returning the updated e/f/g/h lanes.
    vsha256h2q_u32, "sha2", uint32x4_t, abcd: uint32x4_t, wk: uint32x4_t;
    "sha256h2 {0:q}, {1:q}, {2:v}.4s"
);
hash_update!(
    /// Performs the first SHA-256 schedule step on four lanes.
    vsha256su0q_u32, "sha2", uint32x4_t, b: uint32x4_t;
    "sha256su0 {0:v}.4s, {1:v}.4s"
);
hash_update!(
    /// Completes four SHA-256 schedule lanes, including their dependencies.
    vsha256su1q_u32, "sha2", uint32x4_t, b: uint32x4_t, c: uint32x4_t;
    "sha256su1 {0:v}.4s, {1:v}.4s, {2:v}.4s"
);

hash_update_encoded!(
    /// Performs two SHA-512 choose/sigma hash updates (`sha512h q0, q1, v2.2d`).
    vsha512hq_u64, "sha3", uint64x2_t, b: uint64x2_t = "v1", c: uint64x2_t = "v2";
    ".long 0xce628020"
);
hash_update_encoded!(
    /// Performs two SHA-512 majority/sigma hash updates (`sha512h2 q0, q1, v2.2d`).
    vsha512h2q_u64, "sha3", uint64x2_t, b: uint64x2_t = "v1", c: uint64x2_t = "v2";
    ".long 0xce628420"
);
hash_update_encoded!(
    /// Performs the first two SHA-512 schedule lane updates (`sha512su0 v0.2d, v1.2d`).
    vsha512su0q_u64, "sha3", uint64x2_t, b: uint64x2_t = "v1";
    ".long 0xcec08020"
);
hash_update_encoded!(
    /// Completes two independent SHA-512 schedule lanes (`sha512su1 v0.2d, v1.2d, v2.2d`).
    vsha512su1q_u64, "sha3", uint64x2_t, b: uint64x2_t = "v1", c: uint64x2_t = "v2";
    ".long 0xce628820"
);
