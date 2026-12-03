//! Byte table lookup and table extension over one to four consecutive vectors.
use super::*;

#[inline]
fn lookup<const TABLE: usize, const LANES: usize>(
    table: [u8; TABLE],
    indices: [u8; LANES],
    mut result: [u8; LANES],
) -> [u8; LANES] {
    let mut lane = 0;
    while lane < LANES {
        let index = indices[lane] as usize;
        if index < TABLE {
            result[lane] = table[index];
        }
        lane += 1;
    }
    result
}

macro_rules! zero_lookup {
    ($name:ident, $table:ty, $indices:ty, $out:ty, $bytes:literal, $lanes:literal) => {
        /// Looks up byte indices, returning zero for indices outside the table.
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(table: $table, indices: $indices) -> $out {
            // SAFETY: the vectors and table components are consecutive bytes.
            // Signed and polynomial lanes preserve the same bit patterns.
            unsafe {
                crate::mem::transmute(lookup::<$bytes, $lanes>(
                    crate::mem::transmute(table), crate::mem::transmute(indices), [0u8; $lanes],
                ))
            }
        }
    };
}

macro_rules! extend_lookup {
    ($name:ident, $table:ty, $indices:ty, $out:ty, $bytes:literal, $lanes:literal) => {
        /// Looks up byte indices, keeping the input lane for indices outside the table.
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(input: $out, table: $table, indices: $indices) -> $out {
            // SAFETY: the vectors and table components are consecutive bytes.
            // Signed and polynomial lanes preserve the same bit patterns.
            unsafe {
                crate::mem::transmute(lookup::<$bytes, $lanes>(
                    crate::mem::transmute(table), crate::mem::transmute(indices),
                    crate::mem::transmute(input),
                ))
            }
        }
    };
}

zero_lookup!(vqtbl1_p8, poly8x16_t, uint8x8_t, poly8x8_t, 16, 8);
zero_lookup!(vqtbl1_s8, int8x16_t, uint8x8_t, int8x8_t, 16, 8);
zero_lookup!(vqtbl1_u8, uint8x16_t, uint8x8_t, uint8x8_t, 16, 8);
zero_lookup!(vqtbl1q_p8, poly8x16_t, uint8x16_t, poly8x16_t, 16, 16);
zero_lookup!(vqtbl1q_u8, uint8x16_t, uint8x16_t, uint8x16_t, 16, 16);
zero_lookup!(vqtbl2_p8, poly8x16x2_t, uint8x8_t, poly8x8_t, 32, 8);
zero_lookup!(vqtbl2_s8, int8x16x2_t, uint8x8_t, int8x8_t, 32, 8);
zero_lookup!(vqtbl2_u8, uint8x16x2_t, uint8x8_t, uint8x8_t, 32, 8);
zero_lookup!(vqtbl2q_p8, poly8x16x2_t, uint8x16_t, poly8x16_t, 32, 16);
zero_lookup!(vqtbl2q_s8, int8x16x2_t, uint8x16_t, int8x16_t, 32, 16);
zero_lookup!(vqtbl3_p8, poly8x16x3_t, uint8x8_t, poly8x8_t, 48, 8);
zero_lookup!(vqtbl3_s8, int8x16x3_t, uint8x8_t, int8x8_t, 48, 8);
zero_lookup!(vqtbl3_u8, uint8x16x3_t, uint8x8_t, uint8x8_t, 48, 8);
zero_lookup!(vqtbl3q_p8, poly8x16x3_t, uint8x16_t, poly8x16_t, 48, 16);
zero_lookup!(vqtbl3q_s8, int8x16x3_t, uint8x16_t, int8x16_t, 48, 16);
zero_lookup!(vqtbl4_p8, poly8x16x4_t, uint8x8_t, poly8x8_t, 64, 8);
zero_lookup!(vqtbl4_s8, int8x16x4_t, uint8x8_t, int8x8_t, 64, 8);
zero_lookup!(vqtbl4_u8, uint8x16x4_t, uint8x8_t, uint8x8_t, 64, 8);
zero_lookup!(vqtbl4q_p8, poly8x16x4_t, uint8x16_t, poly8x16_t, 64, 16);
zero_lookup!(vqtbl4q_s8, int8x16x4_t, uint8x16_t, int8x16_t, 64, 16);
extend_lookup!(vqtbx1_p8, poly8x16_t, uint8x8_t, poly8x8_t, 16, 8);
extend_lookup!(vqtbx1_s8, int8x16_t, uint8x8_t, int8x8_t, 16, 8);
extend_lookup!(vqtbx1_u8, uint8x16_t, uint8x8_t, uint8x8_t, 16, 8);
extend_lookup!(vqtbx1q_p8, poly8x16_t, uint8x16_t, poly8x16_t, 16, 16);
extend_lookup!(vqtbx1q_s8, int8x16_t, uint8x16_t, int8x16_t, 16, 16);
extend_lookup!(vqtbx1q_u8, uint8x16_t, uint8x16_t, uint8x16_t, 16, 16);
extend_lookup!(vqtbx2_p8, poly8x16x2_t, uint8x8_t, poly8x8_t, 32, 8);
extend_lookup!(vqtbx2_s8, int8x16x2_t, uint8x8_t, int8x8_t, 32, 8);
extend_lookup!(vqtbx2_u8, uint8x16x2_t, uint8x8_t, uint8x8_t, 32, 8);
extend_lookup!(vqtbx2q_p8, poly8x16x2_t, uint8x16_t, poly8x16_t, 32, 16);
extend_lookup!(vqtbx2q_s8, int8x16x2_t, uint8x16_t, int8x16_t, 32, 16);
extend_lookup!(vqtbx2q_u8, uint8x16x2_t, uint8x16_t, uint8x16_t, 32, 16);
extend_lookup!(vqtbx3_p8, poly8x16x3_t, uint8x8_t, poly8x8_t, 48, 8);
extend_lookup!(vqtbx3_s8, int8x16x3_t, uint8x8_t, int8x8_t, 48, 8);
extend_lookup!(vqtbx3_u8, uint8x16x3_t, uint8x8_t, uint8x8_t, 48, 8);
extend_lookup!(vqtbx3q_p8, poly8x16x3_t, uint8x16_t, poly8x16_t, 48, 16);
extend_lookup!(vqtbx3q_s8, int8x16x3_t, uint8x16_t, int8x16_t, 48, 16);
extend_lookup!(vqtbx3q_u8, uint8x16x3_t, uint8x16_t, uint8x16_t, 48, 16);
extend_lookup!(vqtbx4_p8, poly8x16x4_t, uint8x8_t, poly8x8_t, 64, 8);
extend_lookup!(vqtbx4_s8, int8x16x4_t, uint8x8_t, int8x8_t, 64, 8);
extend_lookup!(vqtbx4_u8, uint8x16x4_t, uint8x8_t, uint8x8_t, 64, 8);
extend_lookup!(vqtbx4q_p8, poly8x16x4_t, uint8x16_t, poly8x16_t, 64, 16);
extend_lookup!(vqtbx4q_s8, int8x16x4_t, uint8x16_t, int8x16_t, 64, 16);
extend_lookup!(vqtbx4q_u8, uint8x16x4_t, uint8x16_t, uint8x16_t, 64, 16);
zero_lookup!(vtbl1_p8, poly8x8_t, uint8x8_t, poly8x8_t, 8, 8);
zero_lookup!(vtbl1_s8, int8x8_t, int8x8_t, int8x8_t, 8, 8);
zero_lookup!(vtbl1_u8, uint8x8_t, uint8x8_t, uint8x8_t, 8, 8);
zero_lookup!(vtbl2_p8, poly8x8x2_t, uint8x8_t, poly8x8_t, 16, 8);
zero_lookup!(vtbl2_s8, int8x8x2_t, int8x8_t, int8x8_t, 16, 8);
zero_lookup!(vtbl2_u8, uint8x8x2_t, uint8x8_t, uint8x8_t, 16, 8);
zero_lookup!(vtbl3_p8, poly8x8x3_t, uint8x8_t, poly8x8_t, 24, 8);
zero_lookup!(vtbl3_s8, int8x8x3_t, int8x8_t, int8x8_t, 24, 8);
zero_lookup!(vtbl3_u8, uint8x8x3_t, uint8x8_t, uint8x8_t, 24, 8);
zero_lookup!(vtbl4_p8, poly8x8x4_t, uint8x8_t, poly8x8_t, 32, 8);
zero_lookup!(vtbl4_s8, int8x8x4_t, int8x8_t, int8x8_t, 32, 8);
zero_lookup!(vtbl4_u8, uint8x8x4_t, uint8x8_t, uint8x8_t, 32, 8);
extend_lookup!(vtbx1_p8, poly8x8_t, uint8x8_t, poly8x8_t, 8, 8);
extend_lookup!(vtbx1_s8, int8x8_t, int8x8_t, int8x8_t, 8, 8);
extend_lookup!(vtbx1_u8, uint8x8_t, uint8x8_t, uint8x8_t, 8, 8);
extend_lookup!(vtbx2_p8, poly8x8x2_t, uint8x8_t, poly8x8_t, 16, 8);
extend_lookup!(vtbx2_s8, int8x8x2_t, int8x8_t, int8x8_t, 16, 8);
extend_lookup!(vtbx2_u8, uint8x8x2_t, uint8x8_t, uint8x8_t, 16, 8);
extend_lookup!(vtbx3_p8, poly8x8x3_t, uint8x8_t, poly8x8_t, 24, 8);
extend_lookup!(vtbx3_s8, int8x8x3_t, int8x8_t, int8x8_t, 24, 8);
extend_lookup!(vtbx3_u8, uint8x8x3_t, uint8x8_t, uint8x8_t, 24, 8);
extend_lookup!(vtbx4_p8, poly8x8x4_t, uint8x8_t, poly8x8_t, 32, 8);
extend_lookup!(vtbx4_s8, int8x8x4_t, int8x8_t, int8x8_t, 32, 8);
extend_lookup!(vtbx4_u8, uint8x8x4_t, uint8x8_t, uint8x8_t, 32, 8);
