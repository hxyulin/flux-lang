//! Architecture-specific SIMD intrinsics (x86-64 and AArch64 NEON).

use super::*;

impl Lower<'_, '_, '_> {
    /// Packed values exist only inside the operation; Rust calls retain the
    /// ordinary memory aggregate convention used by the embedded vector types.
    pub(super) fn x86_intrinsic(
        &mut self,
        func: FunctionId,
        generic_args: &[Ty],
        args: &[Operand],
        dest: &Place,
        target: Option<flux_mir::BasicBlock>,
    ) {
        use keel_ir::{BinaryOp, Intrinsic, VectorBinaryOp, VectorType};
        let name = self.ctx.hir.items.functions[func].name;
        let first = self.operand(&args[0])[0];
        if name.as_str() == "__x86_mm_prefetch" {
            let TyKind::Value(strategy) = generic_args[0].kind() else {
                unreachable!("validated prefetch strategy")
            };
            // Baseline x86-64 uses the same locality hints for read and write prefetches.
            let id = match strategy.bits() & 3 {
                0 => Intrinsic::X86Prefetchnta,
                1 => Intrinsic::X86Prefetcht2,
                2 => Intrinsic::X86Prefetcht1,
                3 => Intrinsic::X86Prefetcht0,
                _ => unreachable!("validated prefetch strategy"),
            };
            self.b.ins().intrinsic(id, &[first]);
            match target {
                Some(target) => {
                    self.b.ins().jump(self.blocks[target.index()], &[]);
                }
                None => {
                    self.b.ins().trap();
                }
            }
            return;
        }
        let value = match name.as_str() {
            name if !matches!(
                name,
                "__x86_mm_shuffle_epi32"
                    | "__x86_mm_alignr_epi8"
                    | "__x86_mm256_alignr_epi8"
                    | "__x86_mm_blend_epi16"
                    | "__x86_mm_extract_epi32"
            ) && name.starts_with("__x86_mm") =>
            {
                enum Operation {
                    Load,
                    Binary(VectorBinaryOp),
                    Compare(IntCC),
                    Native(Intrinsic),
                    Native3(Intrinsic),
                    Immediate(Intrinsic),
                    Shift(Intrinsic),
                    Mask(Intrinsic),
                    Shift32(Intrinsic),
                }
                use Operation::*;
                let (shape, operation) = match name {
                    "__x86_mm512_xor_si512" => (VectorType::I64x8, Binary(VectorBinaryOp::Xor)),
                    "__x86_mm512_loadu_si512" => (VectorType::I64x8, Load),
                    "__x86_mm_clmulepi64_si128" => {
                        (VectorType::I64x2, Immediate(Intrinsic::X86Pclmulqdq128))
                    }
                    "__x86_mm256_clmulepi64_epi128" => {
                        (VectorType::I64x4, Immediate(Intrinsic::X86Vpclmulqdq256))
                    }
                    "__x86_mm512_clmulepi64_epi128" => {
                        (VectorType::I64x8, Immediate(Intrinsic::X86Vpclmulqdq512))
                    }
                    "__x86_mm_sha256msg1_epu32" => {
                        (VectorType::I32x4, Native(Intrinsic::X86Sha256msg1))
                    }
                    "__x86_mm_sha256msg2_epu32" => {
                        (VectorType::I32x4, Native(Intrinsic::X86Sha256msg2))
                    }
                    "__x86_mm_sha256rnds2_epu32" => {
                        (VectorType::I32x4, Native3(Intrinsic::X86Sha256rnds2))
                    }
                    "__x86_mm_and_si128" => (VectorType::I8x16, Binary(VectorBinaryOp::And)),
                    "__x86_mm_or_si128" => (VectorType::I8x16, Binary(VectorBinaryOp::Or)),
                    "__x86_mm_xor_si128" => (VectorType::I8x16, Binary(VectorBinaryOp::Xor)),
                    "__x86_mm_add_epi32" => (VectorType::I32x4, Binary(VectorBinaryOp::Iadd)),
                    "__x86_mm_add_epi64" => (VectorType::I64x2, Binary(VectorBinaryOp::Iadd)),
                    "__x86_mm_sub_epi16" => (VectorType::I16x8, Binary(VectorBinaryOp::Isub)),
                    "__x86_mm_mullo_epi16" => (VectorType::I16x8, Binary(VectorBinaryOp::Imul)),
                    "__x86_mm_cmpeq_epi8" => (VectorType::I8x16, Compare(IntCC::Eq)),
                    "__x86_mm_cmpgt_epi8" => (VectorType::I8x16, Compare(IntCC::Sgt)),
                    "__x86_mm_loadu_si128" => (VectorType::I8x16, Load),
                    "__x86_mm_load_si128" => (VectorType::I8x16, Load),
                    "__x86_mm_movemask_epi8" => {
                        (VectorType::I8x16, Mask(Intrinsic::X86SsePmovmskb128))
                    }
                    "__x86_mm_shuffle_epi8" => {
                        (VectorType::I8x16, Native(Intrinsic::X86Ssse3Pshufb128))
                    }
                    "__x86_mm_slli_epi16" => (VectorType::I16x8, Shift(Intrinsic::X86Sse2Psllw128)),
                    "__x86_mm_srli_epi16" => (VectorType::I16x8, Shift(Intrinsic::X86Sse2Psrlw128)),
                    "__x86_mm_slli_epi32" => (VectorType::I32x4, Shift(Intrinsic::X86Sse2Pslld128)),
                    "__x86_mm_srli_epi32" => (VectorType::I32x4, Shift(Intrinsic::X86Sse2Psrld128)),
                    "__x86_mm_slli_epi64" => (VectorType::I64x2, Shift(Intrinsic::X86Sse2Psllq128)),
                    "__x86_mm_srli_epi64" => (VectorType::I64x2, Shift(Intrinsic::X86Sse2Psrlq128)),
                    "__x86_mm256_and_si256" => (VectorType::I8x32, Binary(VectorBinaryOp::And)),
                    "__x86_mm256_or_si256" => (VectorType::I8x32, Binary(VectorBinaryOp::Or)),
                    "__x86_mm256_xor_si256" => (VectorType::I8x32, Binary(VectorBinaryOp::Xor)),
                    "__x86_mm256_add_epi32" => (VectorType::I32x8, Binary(VectorBinaryOp::Iadd)),
                    "__x86_mm256_add_epi64" => (VectorType::I64x4, Binary(VectorBinaryOp::Iadd)),
                    "__x86_mm256_sub_epi16" => (VectorType::I16x16, Binary(VectorBinaryOp::Isub)),
                    "__x86_mm256_mullo_epi16" => (VectorType::I16x16, Binary(VectorBinaryOp::Imul)),
                    "__x86_mm256_cmpeq_epi8" => (VectorType::I8x32, Compare(IntCC::Eq)),
                    "__x86_mm256_cmpgt_epi8" => (VectorType::I8x32, Compare(IntCC::Sgt)),
                    "__x86_mm256_loadu_si256" => (VectorType::I8x32, Load),
                    "__x86_mm256_load_si256" => (VectorType::I8x32, Load),
                    "__x86_mm256_movemask_epi8" => {
                        (VectorType::I8x32, Mask(Intrinsic::X86Avx2Vpmovmskb256))
                    }
                    "__x86_mm256_shuffle_epi8" => {
                        (VectorType::I8x32, Native(Intrinsic::X86Avx2Vpshufb256))
                    }
                    "__x86_mm256_slli_epi16" => {
                        (VectorType::I16x16, Shift(Intrinsic::X86Avx2Vpsllw256))
                    }
                    "__x86_mm256_srli_epi16" => {
                        (VectorType::I16x16, Shift(Intrinsic::X86Avx2Vpsrlw256))
                    }
                    "__x86_mm256_slli_epi32" => {
                        (VectorType::I32x8, Shift(Intrinsic::X86Avx2Vpslld256))
                    }
                    "__x86_mm256_srli_epi32" => {
                        (VectorType::I32x8, Shift(Intrinsic::X86Avx2Vpsrld256))
                    }
                    "__x86_mm256_slli_epi64" => {
                        (VectorType::I64x4, Shift(Intrinsic::X86Avx2Vpsllq256))
                    }
                    "__x86_mm256_srli_epi64" => {
                        (VectorType::I64x4, Shift(Intrinsic::X86Avx2Vpsrlq256))
                    }
                    "__x86_mm_mulhi_epu16" => {
                        (VectorType::I16x8, Native(Intrinsic::X86Sse2Pmulhuw128))
                    }
                    "__x86_mm_mul_epu32" => {
                        (VectorType::I32x4, Native(Intrinsic::X86Sse2Pmuludq128))
                    }
                    "__x86_mm_add_epi8" => (VectorType::I8x16, Binary(VectorBinaryOp::Iadd)),
                    "__x86_mm_cmpeq_epi16" => (VectorType::I16x8, Compare(IntCC::Eq)),
                    "__x86_mm_cmpeq_epi32" => (VectorType::I32x4, Compare(IntCC::Eq)),
                    "__x86_mm_cmpgt_epi16" => (VectorType::I16x8, Compare(IntCC::Sgt)),
                    "__x86_mm_cmpgt_epi32" => (VectorType::I32x4, Compare(IntCC::Sgt)),
                    "__x86_mm_packs_epi16" => {
                        (VectorType::I16x8, Native(Intrinsic::X86Sse2Packsswb128))
                    }
                    "__x86_mm_packs_epi32" => {
                        (VectorType::I32x4, Native(Intrinsic::X86Sse2Packssdw128))
                    }
                    "__x86_mm_srli_si128" => {
                        (VectorType::I8x16, Shift32(Intrinsic::X86Sse2Psrldq128))
                    }
                    _ => unreachable!("registered vector operation"),
                };
                let ty = Type::Vector(shape);
                let a = self.b.ins().load(ty, first);
                match operation {
                    Load => a,
                    Mask(id) => {
                        let inst = self.b.ins().intrinsic(id, &[a]);
                        self.b.function().inst_results(inst)[0]
                    }
                    Shift(id) | Shift32(id) => {
                        let TyKind::Value(count) = generic_args[0].kind() else {
                            unreachable!("validated immediate")
                        };
                        let ty = if matches!(operation, Shift32(_)) {
                            Type::I32
                        } else {
                            Type::I64
                        };
                        let count = self.b.ins().iconst(ty, count.bits() as i64);
                        let inst = self.b.ins().intrinsic(id, &[a, count]);
                        self.b.function().inst_results(inst)[0]
                    }
                    Binary(_) | Compare(_) | Native(_) | Native3(_) | Immediate(_) => {
                        let second = self.operand(&args[1])[0];
                        let b = self.b.ins().load(ty, second);
                        match operation {
                            Binary(op) => self.b.ins().vector_binary(op, a, b),
                            Compare(cc) => self.b.ins().vicmp(cc, a, b),
                            Native(id) => {
                                let inst = self.b.ins().intrinsic(id, &[a, b]);
                                self.b.function().inst_results(inst)[0]
                            }
                            Native3(id) => {
                                let third = self.operand(&args[2])[0];
                                let c = self.b.ins().load(ty, third);
                                let inst = self.b.ins().intrinsic(id, &[a, b, c]);
                                self.b.function().inst_results(inst)[0]
                            }
                            Immediate(id) => {
                                let TyKind::Value(immediate) = generic_args[0].kind() else {
                                    unreachable!("validated immediate")
                                };
                                let immediate =
                                    self.b.ins().iconst(Type::I32, immediate.bits() as i64);
                                let inst = self.b.ins().intrinsic(id, &[a, b, immediate]);
                                self.b.function().inst_results(inst)[0]
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            }
            "__x86_mm_shuffle_epi32" => {
                let ty = Type::Vector(VectorType::I8x16);
                let a = self.b.ins().load(ty, first);
                let TyKind::Value(immediate) = generic_args[0].kind() else {
                    unreachable!("validated immediate")
                };
                let immediate = immediate.bits() as usize;
                let lanes = (0..16)
                    .map(|i| (((immediate >> (2 * (i / 4))) & 3) * 4 + i % 4) as u8)
                    .collect();
                self.b.ins().vshuffle(a, a, lanes)
            }
            "__x86_mm_alignr_epi8" => {
                let ty = Type::Vector(VectorType::I8x16);
                let a = self.b.ins().load(ty, first);
                let TyKind::Value(immediate) = generic_args[0].kind() else {
                    unreachable!("validated immediate")
                };
                let immediate = immediate.bits() as usize;
                let second = self.operand(&args[1])[0];
                let b = self.b.ins().load(ty, second);
                let zero = self.b.ins().iconst(Type::I8, 0);
                let mut result = self.b.ins().vsplat(ty, zero);
                for i in 0..16 {
                    let source = i % 16 + immediate;
                    if source < 32 {
                        let lane = self.b.ins().vextract(
                            if source < 16 { b } else { a },
                            (i / 16 * 16 + source % 16) as u8,
                        );
                        result = self.b.ins().vinsert(result, lane, i as u8);
                    }
                }
                result
            }
            "__x86_mm256_alignr_epi8" => {
                let ty = Type::Vector(VectorType::I8x32);
                let a = self.b.ins().load(ty, first);
                let TyKind::Value(immediate) = generic_args[0].kind() else {
                    unreachable!("validated immediate")
                };
                let immediate = immediate.bits() as usize;
                let second = self.operand(&args[1])[0];
                let b = self.b.ins().load(ty, second);
                let zero = self.b.ins().iconst(Type::I8, 0);
                let mut result = self.b.ins().vsplat(ty, zero);
                for i in 0..32 {
                    let source = i % 16 + immediate;
                    if source < 32 {
                        let lane = self.b.ins().vextract(
                            if source < 16 { b } else { a },
                            (i / 16 * 16 + source % 16) as u8,
                        );
                        result = self.b.ins().vinsert(result, lane, i as u8);
                    }
                }
                result
            }
            "__x86_mm_blend_epi16" => {
                let ty = Type::Vector(VectorType::I8x16);
                let a = self.b.ins().load(ty, first);
                let TyKind::Value(immediate) = generic_args[0].kind() else {
                    unreachable!("validated immediate")
                };
                let immediate = immediate.bits() as usize;
                let second = self.operand(&args[1])[0];
                let b = self.b.ins().load(ty, second);
                let lanes = (0..16)
                    .map(|i| {
                        (i + if immediate & (1 << (i / 2)) != 0 {
                            16
                        } else {
                            0
                        }) as u8
                    })
                    .collect();
                self.b.ins().vshuffle(a, b, lanes)
            }
            "__x86_mm_extract_epi32" => {
                let TyKind::Value(lane) = generic_args[0].kind() else {
                    unreachable!("validated lane")
                };
                let vector = self.b.ins().load(Type::Vector(VectorType::I32x4), first);
                self.b.ins().vextract(vector, lane.bits() as u8)
            }
            "__x86_cpuid" => {
                let leaf = first;
                let subleaf = self.operand(&args[1])[0];
                let register = self.operand(&args[2])[0];
                let inst = self
                    .b
                    .ins()
                    .intrinsic(Intrinsic::X86Cpuid, &[leaf, subleaf]);
                let result = self.b.function().inst_results(inst)[0];
                let register = self.b.ins().convert(ConvertOp::Uext, Type::I128, register);
                let bits = self.b.ins().iconst(Type::I128, 32);
                let shift = self.b.ins().binary(BinaryOp::Imul, register, bits);
                let result = self.b.ins().binary(BinaryOp::Ushr, result, shift);
                self.b.ins().convert(ConvertOp::Trunc, Type::I32, result)
            }
            "__x86_xgetbv" => {
                let inst = self.b.ins().intrinsic(Intrinsic::X86CpuXcr0, &[]);
                self.b.function().inst_results(inst)[0]
            }
            _ => unreachable!("registered x86 intrinsic"),
        };
        if name.as_str().contains("movemask")
            || matches!(
                name.as_str(),
                "__x86_cpuid" | "__x86_xgetbv" | "__x86_mm_extract_epi32"
            )
        {
            self.write(dest, &[value]);
        } else {
            let (Location::Memory(address), _) = self.locate(dest) else {
                unreachable!("x86 vector aggregates live in memory")
            };
            self.b.ins().store(value, address);
        }
        match target {
            Some(target) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            None => {
                self.b.ins().trap();
            }
        }
    }

    /// NEON values use the ordinary indirect array aggregate convention at
    /// Rust calls; only the operation itself introduces packed Keel values.
    pub(super) fn neon_intrinsic(
        &mut self,
        func: FunctionId,
        generic_args: &[Ty],
        args: &[Operand],
        dest: &Place,
        target: Option<flux_mir::BasicBlock>,
    ) {
        use keel_ir::{NeonIntrinsic, VectorBinaryOp, VectorType};
        let symbol = self.ctx.hir.items.functions[func].name;
        let name = symbol
            .as_str()
            .strip_prefix("__neon_")
            .expect("NEON intrinsic");
        let first = self.operand(&args[0])[0];
        let bytes = Type::Vector(VectorType::I8x16);
        let words = Type::Vector(VectorType::I64x2);
        let narrow = matches!(
            name,
            "vdup_n_u8" | "vceq_u8" | "vorr_u8" | "vcltz_s8" | "vcgez_s8"
        );
        // Keel's generic lane operations use native NEON on 128-bit vectors.
        // Duplicate an eight-byte input and keep only the low half of the
        // result. Each lane is independent, and memory accesses stay 8 bytes.
        let load_bytes = |builder: &mut FunctionBuilder<'_>, address| {
            if narrow {
                let word = builder.ins().load(Type::I64, address);
                let pair = builder.ins().vsplat(words, word);
                builder.ins().convert(ConvertOp::Bitcast, bytes, pair)
            } else {
                builder.ins().load(bytes, address)
            }
        };
        let value = match name {
            "vshrn_n_u16" => {
                let TyKind::Value(shift) = generic_args[0].kind() else {
                    unreachable!("validated constant shift")
                };
                let input = self.b.ins().load(Type::Vector(VectorType::I16x8), first);
                let shift = self.b.ins().iconst(Type::I32, shift.bits() as i64);
                let half = self.b.ins().neon(
                    NeonIntrinsic::Shrn,
                    Type::Vector(VectorType::I8x8),
                    &[input, shift],
                );
                // Eight bytes in memory are a word, as every other intrinsic
                // reads and writes them. Searches take the mask as a `u64`
                // next, and get it without going through memory.
                let word = Type::Vector(VectorType::I64x1);
                let half = self.b.ins().convert(ConvertOp::Bitcast, word, half);
                self.b.ins().vextract(half, 0)
            }
            "vpmaxq_u8" => {
                let second = self.operand(&args[1])[0];
                let a = load_bytes(&mut self.b, first);
                let b = load_bytes(&mut self.b, second);
                self.b.ins().vector_binary(VectorBinaryOp::Pumax, a, b)
            }
            "vdup_n_u8" | "vdupq_n_u8" => self.b.ins().vsplat(bytes, first),
            "vcltz_s8" | "vcgez_s8" => {
                let a = load_bytes(&mut self.b, first);
                let zero = self.b.ins().iconst(Type::I8, 0);
                let zero = self.b.ins().vsplat(bytes, zero);
                self.b.ins().vicmp(
                    if name == "vcltz_s8" {
                        IntCC::Slt
                    } else {
                        IntCC::Sge
                    },
                    a,
                    zero,
                )
            }
            "vld1_u8" => self.b.ins().load(Type::I64, first),
            "vst1_u8" => {
                let second = self.operand(&args[1])[0];
                let vector = self.b.ins().load(Type::I64, second);
                self.b.ins().store(vector, first);
                vector
            }
            "vget_lane_u64" => self.b.ins().load(Type::I64, first),
            "vgetq_lane_u64" => {
                let TyKind::Value(lane) = generic_args[0].kind() else {
                    unreachable!("validated constant lane")
                };
                let vector = self.b.ins().load(Type::Vector(VectorType::I64x2), first);
                self.b.ins().vextract(vector, lane.bits() as u8)
            }
            _ => {
                // The load intrinsic explicitly promises no alignment. Using
                // the same conservative flags for aggregate inputs is valid.
                let a = load_bytes(&mut self.b, first);
                if name == "vld1q_u8" {
                    a
                } else {
                    let second = self.operand(&args[1])[0];
                    let b = load_bytes(&mut self.b, second);
                    match name {
                        "vceq_u8" | "vceqq_u8" => self.b.ins().vicmp(IntCC::Eq, a, b),
                        "vandq_u8" => self.b.ins().vector_binary(VectorBinaryOp::And, a, b),
                        "vorr_u8" | "vorrq_u8" => {
                            self.b.ins().vector_binary(VectorBinaryOp::Or, a, b)
                        }
                        _ => unreachable!("bounded NEON intrinsic"),
                    }
                }
            }
        };
        if matches!(name, "vgetq_lane_u64" | "vget_lane_u64") {
            self.write(dest, &[value]);
        } else if name != "vst1_u8" {
            let (Location::Memory(address), _) = self.locate(dest) else {
                unreachable!("NEON aggregates live in memory")
            };
            let value = if narrow {
                let pair = self.b.ins().convert(ConvertOp::Bitcast, words, value);
                self.b.ins().vextract(pair, 0)
            } else {
                value
            };
            self.b.ins().store(value, address);
        }
        match target {
            Some(target) => {
                self.b.ins().jump(self.blocks[target.index()], &[]);
            }
            None => {
                self.b.ins().trap();
            }
        }
    }
}
