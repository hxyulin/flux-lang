//! Byte table lookup and table extension over one to four consecutive vectors.
use super::*;

/// Looks up byte indices in the vectors `$part`, which the consecutive registers
/// `$register` hold. Indices outside the table give zero.
macro_rules! zero_lookup {
    ($name:ident, $table:ident: $tables:ty, $indices:ty, $out:ty, $shape:literal, $list:literal,
     $($register:literal = $part:expr),+) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name($table: $tables, indices: $indices) -> $out {
            let result;
            // SAFETY: the instruction reads only the given registers.
            unsafe {
                crate::arch::asm!(concat!("tbl {0:v}.", $shape, ", {{", $list, "}}, {1:v}.", $shape),
                                  lateout(vreg) result, in(vreg) indices, $(in($register) $part,)+
                                  options(nomem, nostack));
            }
            result
        }
    };
}

/// Like `zero_lookup`, but indices outside the table keep the input's byte.
macro_rules! extend_lookup {
    ($name:ident, $table:ident: $tables:ty, $indices:ty, $out:ty, $shape:literal, $list:literal,
     $($register:literal = $part:expr),+) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(mut input: $out, $table: $tables, indices: $indices) -> $out {
            // SAFETY: the instruction reads only the given registers.
            unsafe {
                crate::arch::asm!(concat!("tbx {0:v}.", $shape, ", {{", $list, "}}, {1:v}.", $shape),
                                  inout(vreg) input, in(vreg) indices, $(in($register) $part,)+
                                  options(nomem, nostack));
            }
            input
        }
    };
}

/// Table extension for an odd number of 8-byte vectors: the last register is
/// only half full, so indices from `$bytes` on keep the input's byte.
macro_rules! extend_half_lookup {
    ($name:ident, $extend:ident, $table:ident: $tables:ty, $indices:ty, $out:ty, $select:ident,
     $bytes:literal, $value:expr) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(input: $out, $table: $tables, indices: $indices) -> $out {
            // SAFETY: both types hold eight bytes.
            let indices = unsafe { crate::mem::transmute::<$indices, uint8x8_t>(indices) };
            let inside = vclt_u8(indices, vdup_n_u8($bytes));
            $select(inside, $extend(input, $value, indices), input)
        }
    };
}

zero_lookup!(vqtbl1_p8, table: poly8x16_t, uint8x8_t, poly8x8_t, "8b", "v0.16b", "v0" = table);
zero_lookup!(vqtbl1_s8, table: int8x16_t, uint8x8_t, int8x8_t, "8b", "v0.16b", "v0" = table);
zero_lookup!(vqtbl1_u8, table: uint8x16_t, uint8x8_t, uint8x8_t, "8b", "v0.16b", "v0" = table);
zero_lookup!(vqtbl1q_p8, table: poly8x16_t, uint8x16_t, poly8x16_t, "16b", "v0.16b", "v0" = table);
zero_lookup!(vqtbl1q_u8, table: uint8x16_t, uint8x16_t, uint8x16_t, "16b", "v0.16b", "v0" = table);
zero_lookup!(
    vqtbl2_p8,
    table: poly8x16x2_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
zero_lookup!(
    vqtbl2_s8,
    table: int8x16x2_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
zero_lookup!(
    vqtbl2_u8,
    table: uint8x16x2_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
zero_lookup!(
    vqtbl2q_p8,
    table: poly8x16x2_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
zero_lookup!(
    vqtbl2q_s8,
    table: int8x16x2_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
zero_lookup!(
    vqtbl3_p8,
    table: poly8x16x3_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
zero_lookup!(
    vqtbl3_s8,
    table: int8x16x3_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
zero_lookup!(
    vqtbl3_u8,
    table: uint8x16x3_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
zero_lookup!(
    vqtbl3q_p8,
    table: poly8x16x3_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
zero_lookup!(
    vqtbl3q_s8,
    table: int8x16x3_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
zero_lookup!(
    vqtbl4_p8,
    table: poly8x16x4_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
zero_lookup!(
    vqtbl4_s8,
    table: int8x16x4_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
zero_lookup!(
    vqtbl4_u8,
    table: uint8x16x4_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
zero_lookup!(
    vqtbl4q_p8,
    table: poly8x16x4_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
zero_lookup!(
    vqtbl4q_s8,
    table: int8x16x4_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(vqtbx1_p8, table: poly8x16_t, uint8x8_t, poly8x8_t, "8b", "v0.16b", "v0" = table);
extend_lookup!(vqtbx1_s8, table: int8x16_t, uint8x8_t, int8x8_t, "8b", "v0.16b", "v0" = table);
extend_lookup!(vqtbx1_u8, table: uint8x16_t, uint8x8_t, uint8x8_t, "8b", "v0.16b", "v0" = table);
extend_lookup!(
    vqtbx1q_p8,
    table: poly8x16_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b",
    "v0" = table
);
extend_lookup!(vqtbx1q_s8, table: int8x16_t, uint8x16_t, int8x16_t, "16b", "v0.16b", "v0" = table);
extend_lookup!(
    vqtbx1q_u8,
    table: uint8x16_t,
    uint8x16_t,
    uint8x16_t,
    "16b",
    "v0.16b",
    "v0" = table
);
extend_lookup!(
    vqtbx2_p8,
    table: poly8x16x2_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx2_s8,
    table: int8x16x2_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx2_u8,
    table: uint8x16x2_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx2q_p8,
    table: poly8x16x2_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx2q_s8,
    table: int8x16x2_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx2q_u8,
    table: uint8x16x2_t,
    uint8x16_t,
    uint8x16_t,
    "16b",
    "v0.16b, v1.16b",
    "v0" = table.0,
    "v1" = table.1
);
extend_lookup!(
    vqtbx3_p8,
    table: poly8x16x3_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx3_s8,
    table: int8x16x3_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx3_u8,
    table: uint8x16x3_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx3q_p8,
    table: poly8x16x3_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx3q_s8,
    table: int8x16x3_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx3q_u8,
    table: uint8x16x3_t,
    uint8x16_t,
    uint8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2
);
extend_lookup!(
    vqtbx4_p8,
    table: poly8x16x4_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(
    vqtbx4_s8,
    table: int8x16x4_t,
    uint8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(
    vqtbx4_u8,
    table: uint8x16x4_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(
    vqtbx4q_p8,
    table: poly8x16x4_t,
    uint8x16_t,
    poly8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(
    vqtbx4q_s8,
    table: int8x16x4_t,
    uint8x16_t,
    int8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
extend_lookup!(
    vqtbx4q_u8,
    table: uint8x16x4_t,
    uint8x16_t,
    uint8x16_t,
    "16b",
    "v0.16b, v1.16b, v2.16b, v3.16b",
    "v0" = table.0,
    "v1" = table.1,
    "v2" = table.2,
    "v3" = table.3
);
zero_lookup!(
    vtbl1_p8,
    table: poly8x8_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_p8(table, vcreate_p8(0))
);
zero_lookup!(
    vtbl1_s8,
    table: int8x8_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_s8(table, vcreate_s8(0))
);
zero_lookup!(
    vtbl1_u8,
    table: uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_u8(table, vcreate_u8(0))
);
zero_lookup!(
    vtbl2_p8,
    table: poly8x8x2_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_p8(table.0, table.1)
);
zero_lookup!(
    vtbl2_s8,
    table: int8x8x2_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_s8(table.0, table.1)
);
zero_lookup!(
    vtbl2_u8,
    table: uint8x8x2_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_u8(table.0, table.1)
);
zero_lookup!(
    vtbl3_p8,
    table: poly8x8x3_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_p8(table.0, table.1),
    "v1" = vcombine_p8(table.2, vcreate_p8(0))
);
zero_lookup!(
    vtbl3_s8,
    table: int8x8x3_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_s8(table.0, table.1),
    "v1" = vcombine_s8(table.2, vcreate_s8(0))
);
zero_lookup!(
    vtbl3_u8,
    table: uint8x8x3_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_u8(table.0, table.1),
    "v1" = vcombine_u8(table.2, vcreate_u8(0))
);
zero_lookup!(
    vtbl4_p8,
    table: poly8x8x4_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_p8(table.0, table.1),
    "v1" = vcombine_p8(table.2, table.3)
);
zero_lookup!(
    vtbl4_s8,
    table: int8x8x4_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_s8(table.0, table.1),
    "v1" = vcombine_s8(table.2, table.3)
);
zero_lookup!(
    vtbl4_u8,
    table: uint8x8x4_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_u8(table.0, table.1),
    "v1" = vcombine_u8(table.2, table.3)
);
extend_half_lookup!(
    vtbx1_p8,
    vqtbx1_p8,
    table: poly8x8_t,
    uint8x8_t,
    poly8x8_t,
    vbsl_p8,
    8,
    vcombine_p8(table, vcreate_p8(0))
);
extend_half_lookup!(
    vtbx1_s8,
    vqtbx1_s8,
    table: int8x8_t,
    int8x8_t,
    int8x8_t,
    vbsl_s8,
    8,
    vcombine_s8(table, vcreate_s8(0))
);
extend_half_lookup!(
    vtbx1_u8,
    vqtbx1_u8,
    table: uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    vbsl_u8,
    8,
    vcombine_u8(table, vcreate_u8(0))
);
extend_lookup!(
    vtbx2_p8,
    table: poly8x8x2_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_p8(table.0, table.1)
);
extend_lookup!(
    vtbx2_s8,
    table: int8x8x2_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_s8(table.0, table.1)
);
extend_lookup!(
    vtbx2_u8,
    table: uint8x8x2_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b",
    "v0" = vcombine_u8(table.0, table.1)
);
extend_half_lookup!(
    vtbx3_p8,
    vqtbx2_p8,
    table: poly8x8x3_t,
    uint8x8_t,
    poly8x8_t,
    vbsl_p8,
    24,
    poly8x16x2_t(vcombine_p8(table.0, table.1), vcombine_p8(table.2, vcreate_p8(0)))
);
extend_half_lookup!(
    vtbx3_s8,
    vqtbx2_s8,
    table: int8x8x3_t,
    int8x8_t,
    int8x8_t,
    vbsl_s8,
    24,
    int8x16x2_t(vcombine_s8(table.0, table.1), vcombine_s8(table.2, vcreate_s8(0)))
);
extend_half_lookup!(
    vtbx3_u8,
    vqtbx2_u8,
    table: uint8x8x3_t,
    uint8x8_t,
    uint8x8_t,
    vbsl_u8,
    24,
    uint8x16x2_t(vcombine_u8(table.0, table.1), vcombine_u8(table.2, vcreate_u8(0)))
);
extend_lookup!(
    vtbx4_p8,
    table: poly8x8x4_t,
    uint8x8_t,
    poly8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_p8(table.0, table.1),
    "v1" = vcombine_p8(table.2, table.3)
);
extend_lookup!(
    vtbx4_s8,
    table: int8x8x4_t,
    int8x8_t,
    int8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_s8(table.0, table.1),
    "v1" = vcombine_s8(table.2, table.3)
);
extend_lookup!(
    vtbx4_u8,
    table: uint8x8x4_t,
    uint8x8_t,
    uint8x8_t,
    "8b",
    "v0.16b, v1.16b",
    "v0" = vcombine_u8(table.0, table.1),
    "v1" = vcombine_u8(table.2, table.3)
);
