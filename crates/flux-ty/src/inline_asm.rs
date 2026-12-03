//! Target register types for Rust inline assembly.
use crate::{Signatures, Ty, TyKind};
use flux_hir::{AsmRegister, ItemTree};

/// Whether `ty` is an embedded SIMD type supported by inline assembly.
pub fn is_vector(items: &ItemTree, ty: Ty) -> bool {
    let TyKind::Adt(adt, _) = ty.kind() else {
        return false;
    };
    let data = &items.structs[adt.strukt];
    (items.is_core_arch_module(data.loc.module, "x86_64")
            && matches!(data.name.as_str(), "__m128i" | "__m128" | "__m128d"))
        || (items.is_core_arch_module(data.loc.module, "aarch64")
                && matches!(
                    data.name.as_str(),
                    "float16x4_t"
                        | "float16x8_t"
                        | "float32x2_t"
                        | "float32x4_t"
                        | "float64x1_t"
                        | "float64x2_t"
                        | "int8x8_t"
                        | "int8x16_t"
                        | "uint8x8_t"
                        | "uint8x16_t"
                        | "int16x4_t"
                        | "int16x8_t"
                        | "uint16x4_t"
                        | "uint16x8_t"
                        | "int32x2_t"
                        | "int32x4_t"
                        | "uint32x2_t"
                        | "uint32x4_t"
                        | "int64x1_t"
                        | "int64x2_t"
                        | "uint64x1_t"
                        | "uint64x2_t"
                        | "poly8x8_t"
                        | "poly8x16_t"
                        | "poly16x4_t"
                        | "poly16x8_t"
                        | "poly64x1_t"
                        | "poly64x2_t"
                ))
}

pub fn supports(items: &ItemTree, sigs: &Signatures, ty: Ty, register: AsmRegister) -> bool {
    if register.output_only() && matches!(ty.kind(), TyKind::FnPtr(_)) {
        return false;
    }
    match register.class() {
        AsmRegister::Const => ty.as_int().is_some(),
        AsmRegister::Sym => matches!(ty.kind(), TyKind::FnPtr(_) | TyKind::RawPtr(..)),
        AsmRegister::Reg => match ty.kind() {
            TyKind::Int(i) => {
                i.bits() <= 64
                    && (register.fixed().is_some()
                        || cfg!(target_arch = "aarch64")
                        || i.bits() >= 16)
            }
            TyKind::Float(_) => true,
            TyKind::FnPtr(_) => true,
            TyKind::RawPtr(_, p) => !sigs.is_unsized(p),
            _ => false,
        },
        AsmRegister::RegByte => {
            cfg!(target_arch = "x86_64") && ty.as_int().is_some_and(|i| i.bits() == 8)
        }
        AsmRegister::XmmReg => {
            cfg!(target_arch = "x86_64")
                && (ty.as_float().is_some()
                    || ty.as_int().is_some_and(|i| matches!(i.bits(), 32 | 64))
                    || is_vector(items, ty))
        }
        AsmRegister::Vreg => {
            cfg!(target_arch = "aarch64")
                && (matches!(ty.kind(), TyKind::Float(_))
                    || ty.as_int().is_some_and(|i| i.bits() <= 64)
                    || is_vector(items, ty))
        }
        _ => unreachable!(),
    }
}
