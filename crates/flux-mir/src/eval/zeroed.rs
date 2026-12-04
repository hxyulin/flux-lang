//! Interpret byte-filled storage when it is read as a typed value.
use super::*;
use crate::layout::{Shape, TagEncoding};

impl Evaluator<'_> {
    pub(super) fn keeps_byte_fill(&self, ty: Ty, byte: u8) -> bool {
        self.maybe_uninit(ty)
            || keeps_array_fill(ty, byte)
            || matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt))
    }

    /// Expand one layer for projections and writes. Its children still
    /// represent raw storage, including fields that do not admit the pattern.
    pub(super) fn expand_byte_fill(
        &mut self,
        ty: Ty,
        byte: u8,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        let layout = self.view_layout(ty, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        if layout.uninhabited {
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        if let TyKind::Array(element, len) = ty.kind() {
            let len = len.as_usize().ok_or_else(|| unsupported_view(range))?;
            if !keeps_array_fill(ty, byte) {
                self.charge_view(len, range)?;
            } else if len > MAX_ELEMENTS {
                return Err(unsupported_view(range));
            }
            return Ok(Value::Aggregate(
                vec![Value::ByteFill { ty: element, byte }; len as usize].into(),
            ));
        }
        if let (TyKind::Adt(adt, _), Shape::Enum { tag, present, .. }) = (ty.kind(), &layout.shape)
        {
            let index = match tag {
                None => *present,
                Some(tag) => {
                    let shift = 128 - u32::from(tag.bytes) * 8;
                    let truncate_tag = |bits| (bits << shift) >> shift;
                    let tag_bits = truncate_tag(u128::from_ne_bytes([byte; 16]));
                    match tag.encoding {
                        TagEncoding::Direct => self
                            .discriminants(adt.strukt)?
                            .iter()
                            .position(|&bits| truncate_tag(bits) == tag_bits)
                            .map(|index| index as u32)
                            .ok_or_else(|| {
                                error(range, "invalid enum discriminant in constant value".into())
                            })?,
                        TagEncoding::Niche {
                            untagged,
                            first,
                            last,
                            start,
                        } => {
                            let relative = truncate_tag(tag_bits.wrapping_sub(start));
                            if relative <= u128::from(last - first) {
                                first + relative as u32
                            } else {
                                untagged
                            }
                        }
                    }
                }
            };
            let fields = flux_solve::variant_fields(self.sigs, ty, index)
                .ok_or_else(|| unsupported_view(range))?;
            self.charge_view(fields.len() as u64, range)?;
            return Ok(Value::Variant {
                strukt: adt.strukt,
                index,
                fields: fields
                    .iter()
                    .map(|&ty| Value::ByteFill { ty, byte })
                    .collect(),
            });
        }
        let fields = flux_solve::fields(self.sigs, ty).ok_or_else(|| unsupported_view(range))?;
        self.charge_view(fields.len() as u64, range)?;
        Ok(Value::Aggregate(
            fields
                .iter()
                .map(|&ty| Value::ByteFill { ty, byte })
                .collect(),
        ))
    }

    pub(super) fn decode_byte_fill(
        &mut self,
        ty: Ty,
        byte: u8,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        if self.keeps_byte_fill(ty, byte) {
            return Ok(Value::ByteFill { ty, byte });
        }
        let bits = u128::from_ne_bytes([byte; 16]);
        let address = bits as u64;
        let value = match ty.kind() {
            TyKind::Bool if byte <= 1 => Value::Bool(byte != 0),
            TyKind::Bool => return Err(error(range, "invalid bool in constant value".into())),
            TyKind::Int(ty) => Value::Int {
                bits: truncate(bits, ty),
                ty,
            },
            TyKind::Char if char::from_u32(bits as u32).is_some() => Value::Int {
                bits: truncate(bits, IntTy::U32),
                ty: IntTy::U32,
            },
            TyKind::Char => return Err(error(range, "invalid char in constant value".into())),
            TyKind::Float(ty) => Value::Float {
                bits: address >> (64 - ty.bits()),
                ty,
            },
            TyKind::RawPtr(mutability, pointee) => match self.sigs.metadata(pointee) {
                flux_ty::Metadata::Thin => Value::RawAddr(address),
                flux_ty::Metadata::Length => Value::PointerOffset {
                    pointer: Arc::new(Value::RawAddr(address)),
                    source: Ty::raw_ptr(mutability, Ty::int(IntTy::U8)),
                    offset: 0,
                    target: ty,
                    len: Some(address),
                },
                _ => return Err(error(range, "invalid null vtable in constant value".into())),
            },
            TyKind::Ref(..) | TyKind::FnPtr(_) => {
                return Err(error(
                    range,
                    if byte == 0 {
                        "invalid null pointer in constant value"
                    } else {
                        "pointer in constant value lacks provenance"
                    }
                    .into(),
                ));
            }
            TyKind::FnDef(_) => Value::unit(),
            _ => {
                let mut value = self.expand_byte_fill(ty, byte, range)?;
                let fields = match &mut value {
                    Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                        Arc::make_mut(fields)
                    }
                    _ => unreachable!("expanded byte-filled storage is an aggregate"),
                };
                for field in fields.iter_mut() {
                    let Value::ByteFill { ty, byte } = *field else {
                        unreachable!()
                    };
                    *field = self.decode_byte_fill(ty, byte, range, depth + 1)?;
                }
                self.validate_lang_value(ty, fields, range)?;
                value
            }
        };
        Ok(value)
    }
}
