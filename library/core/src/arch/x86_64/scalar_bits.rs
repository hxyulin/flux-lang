//! Scalar bit manipulation, carry arithmetic, and CRC32-C.
use crate::arch::asm;

macro_rules! bit_string {
    ($($word:ty, $reg:literal; $test:ident, $set:ident, $reset:ident, $toggle:ident;
        [$($prefix:literal,)*];)+) => {$(
        /// Tests a bit at signed offset `bit` in a bit string.
        ///
        /// # Safety
        /// The word containing the requested bit must be readable.
        pub unsafe fn $test(address: *const $word, bit: $word) -> u8 {
            let result: u8;
            // SAFETY: BT reads only the selected word and SETC reports the selected bit.
            unsafe {
                asm!(concat!(".byte ", $($prefix,)* "0x0f, 0xa3, 0x37"), "setc {result}",
                    result = lateout(reg_byte) result, in("rdi") address, in($reg) bit,
                    options(readonly, nostack));
            }
            result
        }

        bit_string_update!($set, $word, $reg, "0xab", [$($prefix,)*]);
        bit_string_update!($reset, $word, $reg, "0xb3", [$($prefix,)*]);
        bit_string_update!($toggle, $word, $reg, "0xbb", [$($prefix,)*]);
    )+};
}

macro_rules! bit_string_update {
    ($name:ident, $word:ty, $reg:literal, $opcode:literal, [$($prefix:literal,)*]) => {
        /// Updates a bit in a bit string and returns its previous value.
        ///
        /// # Safety
        /// The word containing the requested bit must be readable and writable.
        pub unsafe fn $name(address: *mut $word, bit: $word) -> u8 {
            let result: u8;
            // SAFETY: the caller supplies the writable word selected by the bit offset.
            unsafe {
                asm!(concat!(".byte ", $($prefix,)* "0x0f, ", $opcode, ", 0x37"), "setc {result}",
                    result = lateout(reg_byte) result, in("rdi") address, in($reg) bit,
                    options(nostack));
            }
            result
        }
    };
}

bit_string! {
    i32, "esi"; _bittest, _bittestandset, _bittestandreset, _bittestandcomplement; [];
    i64, "rsi"; _bittest64, _bittestandset64, _bittestandreset64, _bittestandcomplement64; ["0x48, ",];
}

macro_rules! random_steps {
    ($($name:ident, $word:ty, $reg:literal, $feature:literal, $inst:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: &mut $word) -> i32 {
            let sample: $word;
            let success: u8;
            // SAFETY: the feature guarantees the instruction, which initializes both outputs.
            unsafe {
                asm!($inst, "setc {success}", success = out(reg_byte) success,
                    lateout($reg) sample, options(nomem, nostack));
            }
            *value = sample;
            i32::from(success)
        }
    )+};
}

random_steps! {
    _rdrand16_step, u16, "ax", "rdrand", ".byte 0x66, 0x0f, 0xc7, 0xf0";
    _rdrand32_step, u32, "eax", "rdrand", ".byte 0x0f, 0xc7, 0xf0";
    _rdrand64_step, u64, "rax", "rdrand", ".byte 0x48, 0x0f, 0xc7, 0xf0";
    _rdseed16_step, u16, "ax", "rdseed", ".byte 0x66, 0x0f, 0xc7, 0xf8";
    _rdseed32_step, u32, "eax", "rdseed", ".byte 0x0f, 0xc7, 0xf8";
    _rdseed64_step, u64, "rax", "rdseed", ".byte 0x48, 0x0f, 0xc7, 0xf8";
}

macro_rules! carries {
    ($($word:ty; $add:ident, $addx:ident, $sub:ident;)+) => {$(
        pub fn $add(carry: u8, a: $word, b: $word, result: &mut $word) -> u8 {
            let (sum, carry_ab) = a.overflowing_add(b);
            let (sum, carry_in) = sum.overflowing_add((carry != 0) as $word);
            *result = sum;
            (carry_ab || carry_in) as u8
        }

        #[target_feature(enable = "adx")]
        pub fn $addx(carry: u8, a: $word, b: $word, result: &mut $word) -> u8 {
            $add(carry, a, b, result)
        }

        pub fn $sub(borrow: u8, a: $word, b: $word, result: &mut $word) -> u8 {
            let (difference, borrow_ab) = a.overflowing_sub(b);
            let (difference, borrow_in) = difference.overflowing_sub((borrow != 0) as $word);
            *result = difference;
            (borrow_ab || borrow_in) as u8
        }
    )+};
}

carries! {
    u32; _addcarry_u32, _addcarryx_u32, _subborrow_u32;
    u64; _addcarry_u64, _addcarryx_u64, _subborrow_u64;
}

macro_rules! bit_extraction {
    ($($word:ty; $kernel:ident, $extract:ident, $control:ident, $immediate:ident;)+) => {$(
        fn $kernel(a: $word, start: u32, length: u32) -> $word {
            let start = start & 0xff;
            if start >= <$word>::BITS {
                return 0;
            }
            let length = (length & 0xff).min(<$word>::BITS - start);
            if length == 0 {
                return 0;
            }
            (a >> start) & (<$word>::MAX >> (<$word>::BITS - length))
        }

        #[target_feature(enable = "bmi1")]
        pub fn $extract(a: $word, start: u32, length: u32) -> $word {
            $kernel(a, start, length)
        }

        #[target_feature(enable = "bmi1")]
        pub fn $control(a: $word, control: $word) -> $word {
            $kernel(a, control as u32, (control >> 8) as u32)
        }

        #[target_feature(enable = "tbm")]
        #[rustc_legacy_const_generics(1)]
        pub fn $immediate<const CONTROL: $word>(a: $word) -> $word {
            const { assert!(CONTROL < 65_536); }
            $kernel(a, CONTROL as u32, (CONTROL >> 8) as u32)
        }
    )+};
}

bit_extraction! {
    u32; extract_u32, _bextr_u32, _bextr2_u32, _bextri_u32;
    u64; extract_u64, _bextr_u64, _bextr2_u64, _bextri_u64;
}

macro_rules! bmi_words {
    ($($word:ty, $wide:ty; $and_not:ident, $zero_high:ident, $product:ident, $deposit:ident, $extract:ident;)+) => {$(
        #[target_feature(enable = "bmi1")]
        pub fn $and_not(a: $word, b: $word) -> $word { !a & b }

        #[target_feature(enable = "bmi2")]
        pub fn $zero_high(a: $word, index: u32) -> $word {
            let index = index & 0xff;
            if index < <$word>::BITS { a & (((1 as $word) << index) - 1) } else { a }
        }

        #[target_feature(enable = "bmi2")]
        pub fn $product(a: $word, b: $word, high: &mut $word) -> $word {
            let product = (a as $wide) * (b as $wide);
            *high = (product >> <$word>::BITS) as $word;
            product as $word
        }

        #[target_feature(enable = "bmi2")]
        pub fn $deposit(mut a: $word, mut mask: $word) -> $word {
            let mut result = 0;
            while mask != 0 {
                result |= (a & 1) << mask.trailing_zeros();
                a >>= 1;
                mask &= mask.wrapping_sub(1);
            }
            result
        }

        #[target_feature(enable = "bmi2")]
        pub fn $extract(a: $word, mut mask: $word) -> $word {
            let mut result = 0;
            let mut next = 0;
            while mask != 0 {
                result |= ((a >> mask.trailing_zeros()) & 1) << next;
                mask &= mask.wrapping_sub(1);
                next += 1;
            }
            result
        }
    )+};
}

bmi_words! {
    u32, u64; _andn_u32, _bzhi_u32, _mulx_u32, _pdep_u32, _pext_u32;
    u64, u128; _andn_u64, _bzhi_u64, _mulx_u64, _pdep_u64, _pext_u64;
}

macro_rules! bit_masks {
    ($word:ty, $feature:literal; $($name:ident($value:ident) = $expression:expr;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name($value: $word) -> $word { $expression }
    )+};
}

macro_rules! word_masks {
    ($feature:literal; $($name32:ident, $name64:ident, $value:ident => $expression:expr;)+) => {$(
        bit_masks!(u32, $feature; $name32($value) = $expression;);
        bit_masks!(u64, $feature; $name64($value) = $expression;);
    )+};
}

word_masks! {
    "tbm";
    _blcfill_u32, _blcfill_u64, x => x & x.wrapping_add(1);
    _blci_u32, _blci_u64, x => x | !x.wrapping_add(1);
    _blcic_u32, _blcic_u64, x => !x & x.wrapping_add(1);
    _blcmsk_u32, _blcmsk_u64, x => x ^ x.wrapping_add(1);
    _blcs_u32, _blcs_u64, x => x | x.wrapping_add(1);
    _blsfill_u32, _blsfill_u64, x => x | x.wrapping_sub(1);
    _blsic_u32, _blsic_u64, x => !x | x.wrapping_sub(1);
    _t1mskc_u32, _t1mskc_u64, x => !x | x.wrapping_add(1);
    _tzmsk_u32, _tzmsk_u64, x => !x & x.wrapping_sub(1);
}

word_masks! {
    "bmi1";
    _blsi_u32, _blsi_u64, x => x & x.wrapping_neg();
    _blsmsk_u32, _blsmsk_u64, x => x ^ x.wrapping_sub(1);
    _blsr_u32, _blsr_u64, x => x & x.wrapping_sub(1);
}

bit_masks!(u16, "bmi1"; _tzcnt_u16(x) = x.trailing_zeros() as u16;);
bit_masks!(u32, "bmi1"; _tzcnt_u32(x) = x.trailing_zeros(););
bit_masks!(u64, "bmi1"; _tzcnt_u64(x) = u64::from(x.trailing_zeros()););

#[target_feature(enable = "bmi1")]
pub fn _mm_tzcnt_32(value: u32) -> i32 {
    value.trailing_zeros() as i32
}

#[target_feature(enable = "bmi1")]
pub fn _mm_tzcnt_64(value: u64) -> i64 {
    i64::from(value.trailing_zeros())
}
bit_masks!(u32, "lzcnt"; _lzcnt_u32(x) = x.leading_zeros(););
bit_masks!(u64, "lzcnt"; _lzcnt_u64(x) = u64::from(x.leading_zeros()););

#[target_feature(enable = "popcnt")]
pub fn _popcnt32(x: i32) -> i32 { x.count_ones() as i32 }

#[target_feature(enable = "popcnt")]
pub fn _popcnt64(x: i64) -> i32 { x.count_ones() as i32 }

pub fn _bswap(x: i32) -> i32 { x.swap_bytes() }
pub fn _bswap64(x: i64) -> i64 { x.swap_bytes() }

fn crc32c(mut crc: u32, mut input: u64, bits: u32) -> u32 {
    for _ in 0..bits {
        let feedback = (crc ^ input as u32) & 1;
        crc >>= 1;
        if feedback != 0 {
            crc ^= 0x82f6_3b78;
        }
        input >>= 1;
    }
    crc
}

#[target_feature(enable = "sse4.2")]
pub fn _mm_crc32_u8(crc: u32, value: u8) -> u32 { crc32c(crc, u64::from(value), 8) }

#[target_feature(enable = "sse4.2")]
pub fn _mm_crc32_u16(crc: u32, value: u16) -> u32 { crc32c(crc, u64::from(value), 16) }

#[target_feature(enable = "sse4.2")]
pub fn _mm_crc32_u32(crc: u32, value: u32) -> u32 { crc32c(crc, u64::from(value), 32) }

#[target_feature(enable = "sse4.2")]
pub fn _mm_crc32_u64(crc: u64, value: u64) -> u64 { u64::from(crc32c(crc as u32, value, 64)) }
