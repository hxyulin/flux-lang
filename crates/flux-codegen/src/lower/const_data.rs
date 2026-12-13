//! Constant data objects, static storage, vtables, locations, strings and naked assembly.

use super::*;

pub(super) struct ReferencedStorage {
    // Keep the allocation alive while its address is a cache key.
    _owner: Arc<flux_mir::eval::Value>,
    symbol: String,
    length: Option<u64>,
}

impl Ctx<'_> {
    pub(super) fn naked_assembly(
        &mut self,
        instance: Instance,
        body: &Body,
    ) -> Result<String, Vec<Diagnostic>> {
        use flux_hir::AsmTemplatePiece;
        use std::fmt::Write;

        let items = &self.hir.items;
        let function = &items.functions[instance.function];
        let diagnostic = |range, message| {
            let mut error = Diagnostic::new(range, message);
            error.file = function.loc.file;
            vec![error]
        };
        let (template, inputs, range) = body
            .blocks
            .values()
            .flat_map(|block| &block.statements)
            .find_map(|statement| match &statement.kind {
                StatementKind::Assign(
                    _,
                    Rvalue::InlineAsm {
                        template,
                        options,
                        inputs,
                        ..
                    },
                ) if options.naked => Some((template, inputs, statement.range)),
                _ => None,
            })
            .expect("a checked naked function has an assembly body");
        let name = instance_symbol(self.hir, self.symbols, instance);
        let prefix = if is_apple(self.target) { "_" } else { "" };
        let name = format!("{prefix}{name}");
        let mut text = match link_section(function.link_section) {
            Ok(Some(section)) => format!(".section {section}\n"),
            Ok(None) => String::from(".text\n"),
            Err(message) => return Err(diagnostic(function.name_range, message.to_owned())),
        };
        writeln!(text, ".globl {name}").unwrap();
        if generic_instance(items, instance) {
            let directive = if is_apple(self.target) {
                ".weak_definition"
            } else {
                ".weak"
            };
            writeln!(text, "{directive} {name}").unwrap();
        }
        if is_aarch64(self.target) {
            text.push_str(".p2align 2\n");
        }
        writeln!(text, "{name}:").unwrap();
        for piece in template.iter() {
            match *piece {
                AsmTemplatePiece::Text(literal) => text.push_str(literal.as_str()),
                AsmTemplatePiece::Operand { index, .. } => match inputs[index as usize] {
                    Operand::Const(Constant::Fn { function, args, .. }) => {
                        let instance = self.resolve_instance(Instance { function, args });
                        write!(text, "{prefix}{}", self.pointer_symbol(instance)).unwrap();
                    }
                    Operand::Const(Constant::Static { id, .. }) => {
                        write!(text, "{prefix}{}", self.constant_storage(id)).unwrap();
                    }
                    ref operand => {
                        let Some(value) = self.assembly_integer(body, operand) else {
                            return Err(diagnostic(
                                range,
                                "could not evaluate naked assembly constant".to_owned(),
                            ));
                        };
                        text.push_str(&value);
                    }
                },
            }
        }
        // A custom section belongs only to this function.
        text.push_str("\n.text\n");
        Ok(text)
    }

    pub(super) fn assembly_integer(&mut self, body: &Body, operand: &Operand) -> Option<String> {
        use flux_mir::eval::{Value, sign_extend};

        let value = match *operand {
            Operand::Const(Constant::Int { bits, ty }) => Value::Int { bits, ty },
            Operand::Const(Constant::Item { id, args, .. }) => {
                self.constant_item_value(id, args)?
            }
            Operand::Const(Constant::Inline { index, .. }) => self
                .evaluator
                .eval_inline_constant(
                    &body.inline_constants[index as usize],
                    &[],
                    Default::default(),
                )
                .ok()?,
            _ => return None,
        };
        let Value::Int { bits, ty } = value else {
            return None;
        };
        Some(if ty.is_signed() {
            sign_extend(bits, ty).to_string()
        } else {
            bits.to_string()
        })
    }

    pub(super) fn constant_item_value(
        &mut self,
        id: flux_hir::ConstId,
        args: flux_ty::GenericArgs,
    ) -> Option<flux_mir::eval::Value> {
        let instance = flux_solve::traits::resolve_const(
            &self.hir.items,
            &self.typed.sigs,
            flux_ty::ConstInstance { konst: id, args },
        );
        if let Some(value) = self
            .const_values
            .get(instance.konst, instance.args)
            .or_else(|| self.collected.const_values.get(&instance))
            .or_else(|| self.instance_values.get(&instance))
        {
            return Some(value.clone());
        }
        let value = self.evaluator.eval_instance(instance).ok()?;
        self.instance_values.insert(instance, value.clone());
        Some(value)
    }

    /// The data object of the `Location` of `offset` in `file`: its
    /// path as the compiler was given it, and its one-based line and
    /// column, in characters, as rustc counts them.
    pub(super) fn location(&mut self, file: flux_hir::FileId, offset: u32) -> String {
        let items = &self.hir.items;
        let (file, offset) = items.source_offset(file, offset);
        if let Some(name) = self.locations.get(&(file, offset)) {
            return name.clone();
        }
        let (path, line, column) = match items.files.get(&file) {
            Some(source) => {
                let text = source.text();
                let mut at = (offset as usize).min(text.len());
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                let starts = self.line_starts.entry(file).or_insert_with(|| {
                    let ends = text.match_indices('\n').map(|(i, _)| i as u32 + 1);
                    std::iter::once(0).chain(ends).collect()
                });
                // The lines that start at or before `at`; the first starts at 0.
                let line = starts.partition_point(|&start| start as usize <= at);
                let line_start = starts[line - 1] as usize;
                let column = text[line_start..at].chars().count() + 1;
                (source.path.display().to_string(), line, column)
            }
            None => (String::new(), 1, 1),
        };
        let value = flux_mir::eval::Value::caller_location(&path, line, column);
        let strukt = items.lang_enums[&flux_intern::Symbol::intern("Location")];
        let ty = Ty::adt(strukt, items.structs[strukt].name, &[]);
        let name = self.promoted(&value, ty);
        self.locations.insert((file, offset), name.clone());
        name
    }

    /// `value`, of type `ty`, laid out in memory: its bytes and
    /// alignment.
    pub(super) fn value_bytes(
        &mut self,
        value: &flux_mir::eval::Value,
        ty: Ty,
    ) -> (Vec<DataItem>, u32) {
        let ty = flux_solve::traits::normalize(&self.hir.items, &self.typed.sigs, &[], ty);
        let layout = self.layouts.of(ty);
        let mut bytes = vec![0u8; layout.size.max(1) as usize];
        // The addresses, which the linker fills in, by offset.
        let mut addresses: Vec<(usize, String, u32)> = Vec::new();
        self.write_bytes(value, ty, 0, &mut bytes, &mut addresses);
        let mut items = Vec::new();
        let mut at = 0;
        addresses.sort();
        for (offset, symbol, addend) in addresses {
            if offset > at {
                items.push(DataItem::Bytes(bytes[at..offset].to_vec()));
            }
            items.push(DataItem::Ptr { symbol, addend });
            at = offset + 8;
        }
        if at < bytes.len() {
            items.push(DataItem::Bytes(bytes[at..].to_vec()));
        }
        (items, layout.align as u32)
    }

    /// Named constants borrowed by promotion share the static projection
    /// representation, but their data is emitted only when referenced.
    pub(super) fn constant_storage(&mut self, id: flux_hir::ConstId) -> String {
        if let Some(name) = self.statics.get(&id) {
            let imported = self.hir.items.consts[id].extern_symbol.is_some()
                || self
                    .compilation
                    .is_some_and(|c| !owns_static(&self.hir.items, id, c));
            if !imported && self.retained_statics.insert(id) {
                self.pending_statics.push(id);
            }
            if imported && !self.data.iter().any(|data| data.name == *name) {
                self.data.push(DataObject {
                    name: name.clone(),
                    thread_local: false,
                    local: false,
                    literal: false,
                    weak_odr: false,
                    weak: false,
                    section: None,
                    retain: false,
                    hidden: false,
                    init: None,
                });
            }
            return name.clone();
        }
        if let Some(name) = self.named_constants.get(&id) {
            return name.clone();
        }
        let value = self
            .evaluator
            .eval_const(id)
            .expect("promoted constant was evaluated");
        let name = self.promoted(&value, self.typed.sigs.consts[id]);
        self.named_constants.insert(id, name.clone());
        name
    }

    pub(super) fn static_part(
        &self,
        id: flux_hir::ConstId,
        path: &[flux_mir::eval::StaticProjection],
    ) -> (u64, Ty) {
        use flux_mir::eval::StaticProjection as P;
        let mut ty = self.typed.sigs.consts[id];
        let mut variant = 0;
        let mut offset = 0;
        for p in path {
            ty = flux_solve::traits::normalize(&self.hir.items, &self.typed.sigs, &[], ty);
            match *p {
                P::Downcast(v) => variant = v,
                P::Field(i) => {
                    offset += self.layouts.of(ty).field_offset(variant, i);
                    ty = flux_solve::variant_fields(&self.typed.sigs, ty, variant).unwrap()
                        [i as usize];
                    variant = 0;
                }
                P::Index(i) => {
                    ty = ty.sequence_elem().unwrap();
                    offset += self.layouts.of(ty).size * i;
                }
                P::Subslice { from, len } => {
                    let elem = ty.sequence_elem().unwrap();
                    offset += self.layouts.of(elem).size * from;
                    ty = Ty::array(elem, len);
                }
            }
        }
        (offset, ty)
    }

    /// Writes `value`, of type `ty`, into `bytes` at `at`, laid out as
    /// in memory; the addresses it holds go in `addresses`.
    pub(super) fn write_bytes(
        &mut self,
        value: &flux_mir::eval::Value,
        ty: Ty,
        at: usize,
        bytes: &mut [u8],
        addresses: &mut Vec<(usize, String, u32)>,
    ) {
        use flux_mir::eval::Value as V;
        let ty = flux_solve::traits::normalize(&self.hir.items, &self.typed.sigs, &[], ty);
        let put = |bytes: &mut [u8], at: usize, bits: u128, width: usize| {
            bytes[at..at + width].copy_from_slice(&bits.to_le_bytes()[..width]);
        };
        let layout = self.layouts.of(ty);
        match value {
            V::Uninit(_) => {}
            V::ByteFill { byte, .. } => bytes[at..at + layout.size as usize].fill(*byte),
            V::Float { bits, .. } => put(bytes, at, u128::from(*bits), layout.size as usize),
            V::Int { bits, .. } => put(bytes, at, *bits, layout.size as usize),
            V::RawAddr(address) => put(bytes, at, u128::from(*address), 8),
            V::Bool(b) => bytes[at] = u8::from(*b),
            V::Function(instance) => {
                addresses.push((at, self.pointer_symbol(*instance), 0));
            }
            V::DynPointer {
                pointer,
                concrete,
                object,
                mutable,
            } => {
                self.write_bytes(
                    pointer,
                    Ty::new(TyKind::Ref(*mutable, *concrete)),
                    at,
                    bytes,
                    addresses,
                );
                let vtable = self.vtable(*object, *concrete);
                addresses.push((at + 8, vtable, 0));
            }
            V::Static(id) => {
                addresses.push((at, self.constant_storage(*id), 0));
                if let Some(len) =
                    static_slice_metadata(&self.typed.sigs, ty, self.typed.sigs.consts[*id])
                {
                    put(bytes, at + 8, u128::from(len), 8);
                }
            }
            V::StaticPart { id, path } => {
                let (offset, stored) = self.static_part(*id, path);
                let addend = u32::try_from(offset).unwrap_or_else(|_| {
                    let loc = &self.hir.items.consts[*id];
                    let mut d = Diagnostic::new(
                        loc.def_range,
                        "static pointer addends larger than u32 are not supported yet",
                    );
                    d.file = loc.loc.file;
                    self.data_errors.push(d);
                    0
                });
                addresses.push((at, self.constant_storage(*id), addend));
                if let Some(len) = static_slice_metadata(&self.typed.sigs, ty, stored) {
                    put(bytes, at + 8, u128::from(len), 8);
                }
            }
            V::FramePointer { .. } | V::InteriorRef(_) => {
                unreachable!("escaping transient borrows are rejected")
            }
            V::PointerOffset {
                pointer,
                source,
                offset,
                len,
                ..
            } => {
                let mut original = vec![0; self.layouts.of(*source).size as usize];
                let mut pointers = Vec::new();
                self.write_bytes(pointer, *source, 0, &mut original, &mut pointers);
                bytes[at..at + 8].copy_from_slice(&original[..8]);
                for (_, symbol, addend) in pointers.into_iter().filter(|(at, _, _)| *at == 0) {
                    let addend = u64::from(addend)
                        .checked_add(*offset)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or_else(|| {
                            let mut diagnostic = Diagnostic::new(
                                Default::default(),
                                "constant pointer addends larger than u32 are not supported yet",
                            );
                            if let V::Static(id) = pointer.as_ref() {
                                let declaration = &self.hir.items.consts[*id];
                                diagnostic.file = declaration.loc.file;
                                diagnostic.range = declaration.def_range;
                            }
                            self.data_errors.push(diagnostic);
                            0
                        });
                    addresses.push((at, symbol, addend));
                }
                if layout.size > 8 {
                    put(
                        bytes,
                        at + 8,
                        u128::from(len.expect("wide offset pointer has metadata")),
                        8,
                    );
                }
            }
            V::PointerView {
                pointer, source, ..
            } => {
                let stored_size = self.layouts.of(*source).size as usize;
                let size = layout.size as usize;
                let mut storage = vec![0; stored_size];
                let mut pointers = Vec::new();
                self.write_bytes(pointer, *source, 0, &mut storage, &mut pointers);
                // Pointer casts preserve the original allocation and may drop
                // wide metadata, never grow a pointer without new metadata.
                assert!(size <= stored_size);
                bytes[at..at + size].copy_from_slice(&storage[..size]);
                addresses.extend(
                    pointers
                        .into_iter()
                        .filter(|(offset, _, _)| *offset < size)
                        .map(|(offset, symbol, addend)| (at + offset, symbol, addend)),
                );
            }
            V::Ref(pointee) => {
                let (symbol, len) = self.referenced(pointee, ty);
                addresses.push((at, symbol, 0));
                if let Some(len) = len {
                    put(bytes, at + 8, u128::from(len), 8);
                }
            }
            V::Union { field, value } => {
                let ty = flux_solve::fields(&self.typed.sigs, ty).unwrap()[*field as usize];
                self.write_bytes(value, ty, at, bytes, addresses);
            }
            V::Memory { bytes: storage, .. } => {
                storage.copy_data(&mut bytes[at..at + storage.byte_len() as usize]);
                for (offset, ty, value) in storage.pointers() {
                    self.write_bytes(value, ty, at + offset as usize, bytes, addresses);
                }
            }
            V::UnionBytes(raw) => bytes[at..at + raw.len()].copy_from_slice(raw),
            V::Aggregate(elements) if matches!(ty.kind(), TyKind::Array(..)) => {
                let elem = ty.sequence_elem().unwrap_or(Ty::ERROR);
                let stride = self.layouts.of(elem).size as usize;
                for (i, element) in elements.iter().enumerate() {
                    self.write_bytes(element, elem, at + i * stride, bytes, addresses);
                }
            }
            V::Aggregate(fields) => {
                let types = flux_solve::fields(&self.typed.sigs, ty).unwrap_or_default();
                for (i, (field, &field_ty)) in fields.iter().zip(types).enumerate() {
                    let offset = layout.field_offset(0, i as u32) as usize;
                    self.write_bytes(field, field_ty, at + offset, bytes, addresses);
                }
            }
            V::Variant {
                strukt,
                index,
                fields,
            } => {
                let types =
                    flux_solve::variant_fields(&self.typed.sigs, ty, *index).unwrap_or_default();
                for (i, (field, &field_ty)) in fields.iter().zip(types).enumerate() {
                    let offset = layout.field_offset(*index, i as u32) as usize;
                    self.write_bytes(field, field_ty, at + offset, bytes, addresses);
                }
                if let Some((offset, width, bits)) = self.tag_store(ty, *strukt, *index) {
                    put(bytes, at + offset as usize, bits, usize::from(width));
                }
            }
        }
    }

    /// What a value of variant `variant` of `ty`, an enum of `strukt`,
    /// has in its tag: its offset, width and bits; none where the tag
    /// is the variant's own fields (a niche-filling enum's untagged
    /// variant) or there is none.
    pub(super) fn tag_store(
        &mut self,
        ty: Ty,
        strukt: flux_hir::StructId,
        variant: u32,
    ) -> Option<(u64, u8, u128)> {
        let layout = self.layouts.of(ty);
        let Shape::Enum { tag: Some(tag), .. } = &layout.shape else {
            return None;
        };
        let mask = if tag.bytes >= 16 {
            u128::MAX
        } else {
            (1u128 << (8 * u32::from(tag.bytes))) - 1
        };
        let bits = match tag.encoding {
            TagEncoding::Direct => self.discriminant(strukt, variant),
            TagEncoding::Niche { untagged, .. } if untagged == variant => return None,
            TagEncoding::Niche { first, start, .. } => {
                u128::from(variant.wrapping_sub(first)).wrapping_add(start)
            }
        };
        Some((tag.offset, tag.bytes, bits & mask))
    }

    /// The name of the read-only data object holding `value`, of type
    /// `ty`: a promoted constant, shared by identical ones.
    pub(super) fn promoted(&mut self, value: &flux_mir::eval::Value, ty: Ty) -> String {
        let (items, align) = self.value_bytes(value, ty);
        let key = (data_key(&items, align), align);
        if let Some(name) = self.promoted.get(&key) {
            return name.clone();
        }
        let name = content_symbol("promoted", &key.0);
        self.promoted.insert(key, name.clone());
        self.data.push(DataObject {
            name: name.clone(),
            thread_local: false,
            local: true,
            literal: false,
            weak_odr: false,
            weak: false,
            section: None,
            retain: false,
            hidden: false,
            init: Some(DataInit {
                constant: true,
                align,
                items,
            }),
        });
        name
    }

    /// The data object a reference of type `ty` to `pointee`, in a
    /// constant, points to, and for a slice its length.
    pub(super) fn referenced(
        &mut self,
        pointee: &Arc<flux_mir::eval::Value>,
        ty: Ty,
    ) -> (String, Option<u64>) {
        let key = (Arc::as_ptr(pointee) as usize, ty);
        if let Some(stored) = self.referenced_storage.get(&key) {
            return (stored.symbol.clone(), stored.length);
        }
        let target = match ty.kind() {
            TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => t,
            _ => Ty::ERROR,
        };
        let (symbol, length) = match (target.kind(), pointee.as_ref()) {
            (TyKind::Slice(elem), value) if let Some(len) = value.array_len() => {
                let array = Ty::array(elem, len);
                (self.promoted(pointee, array), Some(len))
            }
            // A `str` is its UTF-8 bytes.
            (TyKind::Str | TyKind::CStr, flux_mir::eval::Value::Aggregate(bytes)) => {
                let len = bytes.len() as u64;
                let array = Ty::array(Ty::int(IntTy::U8), len);
                (self.promoted(pointee, array), Some(len))
            }
            _ => (self.promoted(pointee, target), None),
        };
        self.referenced_storage.insert(
            key,
            ReferencedStorage {
                _owner: Arc::clone(pointee),
                symbol: symbol.clone(),
                length,
            },
        );
        (symbol, length)
    }

    /// The name of the read-only data object of `concrete`'s vtable as
    /// trait object `object` ([`flux_mir::vtable`]): the function that
    /// drops a value of the type in place (if it needs one and `core`
    /// has `ptr::drop_in_place`), its size and alignment, then its
    /// slots.
    pub(super) fn vtable(&mut self, object: Ty, concrete: Ty) -> String {
        let (concrete, object) = flux_solve::object_unsize(&self.typed.sigs, concrete, object)
            .unwrap_or((concrete, object));
        if let Some(name) = self.vtables.get(&(object, concrete)) {
            return name.clone();
        }
        let mut key = Vec::new();
        encode_type(object, self.symbols, &mut |bytes| {
            key.extend_from_slice(bytes)
        });
        encode_type(concrete, self.symbols, &mut |bytes| {
            key.extend_from_slice(bytes)
        });
        let name = content_symbol("vtable", &key);
        self.vtables.insert((object, concrete), name.clone());
        let sigs = &self.typed.sigs;
        let layout = self.layouts.of(concrete);
        let word = |value: u64| DataItem::Int {
            ty: Type::I64,
            value: value as i64,
        };
        let drop = match flux_mir::vtable::drop_entry(&self.hir.items, sigs, concrete) {
            Some(instance) => DataItem::Ptr {
                symbol: self.pointer_symbol(instance),
                addend: 0,
            },
            None => DataItem::Zero(8),
        };
        let mut items = vec![drop, word(layout.size), word(layout.align)];
        let entries = flux_mir::vtable::entries(&self.hir.items, sigs, object, concrete);
        for entry in entries {
            items.push(match entry {
                flux_mir::vtable::Entry::Null => DataItem::Zero(8),
                flux_mir::vtable::Entry::Method(instance) => DataItem::Ptr {
                    symbol: self.pointer_symbol(instance),
                    addend: 0,
                },
                flux_mir::vtable::Entry::Super(sup) => DataItem::Ptr {
                    symbol: self.vtable(sup, concrete),
                    addend: 0,
                },
            });
        }
        self.data.push(DataObject {
            name: name.clone(),
            thread_local: false,
            local: true,
            literal: false,
            weak_odr: false,
            weak: false,
            section: None,
            retain: false,
            hidden: false,
            init: Some(DataInit {
                constant: true,
                align: 8,
                items,
            }),
        });
        name
    }

    /// The name of the read-only data object holding `bytes` and a
    /// terminating NUL, shared by identical strings.
    pub(super) fn c_string(&mut self, bytes: &[u8]) -> String {
        if let Some(name) = self.strings.get(bytes) {
            return name.clone();
        }
        let name = content_symbol("str", bytes);
        let mut contents = bytes.to_vec();
        contents.push(0);
        self.data.push(DataObject {
            name: name.clone(),
            thread_local: false,
            local: true,
            literal: false,
            weak_odr: false,
            weak: false,
            section: None,
            retain: false,
            hidden: false,
            init: Some(DataInit {
                constant: true,
                align: 1,
                items: vec![DataItem::Bytes(contents)],
            }),
        });
        self.strings.insert(bytes.into(), name.clone());
        name
    }
}
