//! Compile-time and runtime MIR values, projections, and scalar arithmetic.

use super::*;

/// A value computed at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Unwritten typed storage. Ordinary payload markers stay inside live
    /// frame storage or an enclosing `MaybeUninit<T>` value.
    Uninit(Ty),
    /// Uniformly initialized storage whose bytes have yet to be read as a value.
    ByteFill {
        ty: Ty,
        byte: u8,
    },
    /// An address in live evaluator-owned frame storage; never serialized.
    FramePointer {
        origin: LocalOrigin,
        ty: Ty,
        writable: bool,
        /// Shared cell references can write only inside the cell.
        write_bounds: Option<(u64, u64)>,
    },
    Float {
        bits: u64,
        ty: flux_ty::FloatTy,
    },
    /// Two's complement bits, truncated to the type's width.
    Int {
        bits: u128,
        ty: IntTy,
    },
    Bool(bool),
    /// A function address, retaining its instance for code generation.
    Function(flux_ty::Instance),
    /// A thin raw address without an allocation or reference validity. Kept
    /// distinct from integers so const casts cannot recover its numeric value.
    RawAddr(u64),
    /// A wide trait-object pointer. The backing allocation keeps its concrete
    /// type; the object determines the emitted vtable, including after upcasts.
    DynPointer {
        pointer: Arc<Value>,
        concrete: Ty,
        object: Ty,
        mutable: flux_ty::Mutability,
    },
    /// A tuple or struct, fields in order; `()` has none.
    Aggregate(Arc<[Value]>),
    /// Initialized storage through one union field. Other fields need not be valid.
    Union {
        field: u32,
        value: Arc<Value>,
    },
    /// Fully initialized union bytes with no selected typed field.
    UnionBytes(Arc<[u8]>),
    /// Storage that can contain padding, uninitialized bytes and relocations.
    Memory {
        ty: Ty,
        bytes: Arc<Bytes>,
    },
    /// Variant `index` of enum `strukt`, its fields in order.
    Variant {
        strukt: flux_hir::StructId,
        index: u32,
        fields: Arc<[Value]>,
    },
    /// The address of a static, which reading through gives its
    /// initial value.
    Static(ConstId),
    /// A reference/raw pointer into the original static, not a promoted copy.
    StaticPart {
        id: ConstId,
        path: Arc<[StaticProjection]>,
    },
    /// A shared reference to a value: what it points to, which cannot
    /// change while it is borrowed. A reference to a slice holds the
    /// elements as an aggregate.
    Ref(Arc<Value>),
    /// A transient borrow of interior-mutable storage. Casts must retain
    /// this origin even if the pointer's final pointee type hides it.
    InteriorRef(Arc<Value>),
    /// A pointer cast changes the accessed type, not its backing allocation.
    /// Retain the original pointer type for layout and emitted storage.
    PointerView {
        pointer: Arc<Value>,
        source: Ty,
        target: Ty,
    },
    /// A byte displacement retaining the original allocation. Wrapping
    /// arithmetic may leave the allocation until a later offset re-enters it.
    PointerOffset {
        pointer: Arc<Value>,
        source: Ty,
        offset: u64,
        target: Ty,
        len: Option<u64>,
    },
}

/// Constant projections contain no frame-local indices or dereferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticProjection {
    Field(u32),
    Index(u64),
    Downcast(u32),
    Subslice { from: u64, len: u64 },
}

/// The stored type at an address path, before any raw pointer reinterpretation.
pub fn static_path_type(
    items: &flux_hir::ItemTree,
    sigs: &Signatures,
    mut ty: Ty,
    path: &[StaticProjection],
) -> Option<Ty> {
    let mut variant = 0;
    for p in path {
        ty = flux_solve::traits::normalize(items, sigs, &[], ty);
        match *p {
            StaticProjection::Downcast(v) => variant = v,
            StaticProjection::Field(i) => {
                ty = *flux_solve::variant_fields(sigs, ty, variant)?.get(i as usize)?;
                variant = 0;
            }
            StaticProjection::Index(_) => ty = ty.sequence_elem()?,
            StaticProjection::Subslice { len, .. } => ty = Ty::array(ty.sequence_elem()?, len),
        }
    }
    Some(flux_solve::traits::normalize(items, sigs, &[], ty))
}

pub(super) fn project_static_value(
    evaluator: &mut Evaluator<'_>,
    base: Ty,
    mut value: Value,
    path: &[StaticProjection],
    range: TextRange,
) -> Result<Value, EvalError> {
    for (index, projection) in path.iter().enumerate() {
        if let Value::ByteFill { ty, byte } = value {
            value = evaluator.expand_byte_fill(ty, byte, range)?;
        }
        value = match (projection, value) {
            (
                StaticProjection::Field(i),
                Value::Aggregate(fields) | Value::Variant { fields, .. },
            ) => fields
                .get(*i as usize)
                .cloned()
                .ok_or_else(|| unsupported_view(range))?,
            (StaticProjection::Field(i), Value::Union { field, value }) if *i == field => {
                (*value).clone()
            }
            (
                StaticProjection::Field(field),
                value @ (Value::Union { .. } | Value::UnionBytes(_) | Value::Memory { .. }),
            ) => {
                let ty = static_path_type(evaluator.items, evaluator.sigs, base, &path[..index])
                    .ok_or_else(|| unsupported_view(range))?;
                evaluator.read_union_field(&value, ty, *field, range)?
            }
            (StaticProjection::Index(i), Value::Aggregate(fields)) => fields
                .get(*i as usize)
                .cloned()
                .ok_or_else(|| error(range, "constant index is out of bounds".into()))?,
            (StaticProjection::Subslice { from, len }, Value::Aggregate(fields)) => {
                let end = from
                    .checked_add(*len)
                    .ok_or_else(|| error(range, "static subslice is out of bounds".into()))?;
                let fields = fields
                    .get(*from as usize..end as usize)
                    .ok_or_else(|| error(range, "static subslice is out of bounds".into()))?;
                Value::Aggregate(fields.into())
            }
            (StaticProjection::Downcast(i), value @ Value::Variant { index, .. })
                if *i == index =>
            {
                value
            }
            _ => {
                return Err(error(
                    range,
                    "static projection in constants is not supported yet".into(),
                ));
            }
        };
    }
    Ok(value)
}

/// Whether an array of type `ty` may be kept as storage filled with `byte`:
/// a large one, whose elements are valid with those bytes.
pub(crate) fn keeps_array_fill(ty: Ty, byte: u8) -> bool {
    match ty.kind() {
        TyKind::Array(element, len) if len.as_usize().is_some_and(|len| len >= MIN_FILL) => {
            match element.kind() {
                TyKind::Int(_) | TyKind::Float(_) => true,
                TyKind::Bool => byte <= 1,
                _ => false,
            }
        }
        _ => false,
    }
}

impl Value {
    /// An array of type `ty` whose elements are all `self`, or `None` if it
    /// has too many.
    pub(crate) fn repeated(self, ty: Ty) -> Option<Value> {
        let count = ty.array_len().unwrap_or(0);
        let byte = match self {
            Value::Int { bits, .. } => bits as u8,
            Value::Float { bits, .. } => bits as u8,
            Value::Bool(b) => u8::from(b),
            _ => 0,
        };
        let pattern = u128::from_ne_bytes([byte; 16]);
        let filled = match self {
            Value::Int { bits, ty } => truncate(pattern, ty) == bits,
            Value::Float { bits, ty } => pattern as u64 >> (64 - ty.bits()) == bits,
            Value::Bool(_) => true,
            _ => false,
        };
        if filled && count <= MAX_FILL && keeps_array_fill(ty, byte) {
            return Some(Value::ByteFill { ty, byte });
        }
        (count <= MAX_ELEMENTS)
            .then(|| Value::Aggregate(std::iter::repeat_n(self, count as usize).collect()))
    }

    /// How many elements the array or slice `self` has.
    pub fn array_len(&self) -> Option<u64> {
        match self {
            Value::Memory { ty, .. } => ty.array_len(),
            Value::Aggregate(elements) => Some(elements.len() as u64),
            Value::ByteFill { ty, .. } => ty.array_len(),
            _ => None,
        }
    }

    /// Substitute function instances stored in qualified promotion trees.
    pub fn map_functions(&self, mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance) -> Self {
        self.map_types_and_functions(&|ty| ty, mapper)
    }

    /// Substitute embedded types and function instances stored in constant values.
    pub(crate) fn map_types_and_functions(
        &self,
        subst_ty: &impl Fn(Ty) -> Ty,
        mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance,
    ) -> Self {
        fn fields(
            values: &Arc<[Value]>,
            subst_ty: &impl Fn(Ty) -> Ty,
            mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance,
        ) -> Option<Arc<[Value]>> {
            let (index, first) = values
                .iter()
                .enumerate()
                .find_map(|(i, value)| changed(value, subst_ty, mapper).map(|value| (i, value)))?;
            let mut out = values[..index].to_vec();
            out.push(first);
            out.extend(
                values[index + 1..]
                    .iter()
                    .map(|value| changed(value, subst_ty, mapper).unwrap_or_else(|| value.clone())),
            );
            Some(out.into())
        }
        fn changed(
            value: &Value,
            subst_ty: &impl Fn(Ty) -> Ty,
            mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance,
        ) -> Option<Value> {
            match value {
                Value::Function(instance) => {
                    let mapped = mapper(*instance);
                    (mapped != *instance).then_some(Value::Function(mapped))
                }
                Value::Aggregate(values) => fields(values, subst_ty, mapper).map(Value::Aggregate),
                Value::Union { field, value } => {
                    changed(value, subst_ty, mapper).map(|value| Value::Union {
                        field: *field,
                        value: Arc::new(value),
                    })
                }
                Value::Variant {
                    strukt,
                    index,
                    fields: values,
                } => fields(values, subst_ty, mapper).map(|fields| Value::Variant {
                    strukt: *strukt,
                    index: *index,
                    fields,
                }),
                Value::Ref(value) => {
                    changed(value, subst_ty, mapper).map(|value| Value::Ref(Arc::new(value)))
                }
                Value::InteriorRef(value) => changed(value, subst_ty, mapper)
                    .map(|value| Value::InteriorRef(Arc::new(value))),
                Value::PointerView {
                    pointer,
                    source,
                    target,
                } => {
                    let mapped_pointer = changed(pointer, subst_ty, mapper);
                    let mapped_source = subst_ty(*source);
                    let mapped_target = subst_ty(*target);
                    (mapped_pointer.is_some()
                        || mapped_source != *source
                        || mapped_target != *target)
                        .then(|| Value::PointerView {
                            pointer: mapped_pointer.map_or_else(|| pointer.clone(), Arc::new),
                            source: mapped_source,
                            target: mapped_target,
                        })
                }
                Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    target,
                    len,
                } => {
                    let mapped_pointer = changed(pointer, subst_ty, mapper);
                    let mapped_source = subst_ty(*source);
                    let mapped_target = subst_ty(*target);
                    (mapped_pointer.is_some()
                        || mapped_source != *source
                        || mapped_target != *target)
                        .then(|| Value::PointerOffset {
                            pointer: mapped_pointer.map_or_else(|| pointer.clone(), Arc::new),
                            source: mapped_source,
                            offset: *offset,
                            target: mapped_target,
                            len: *len,
                        })
                }
                Value::DynPointer {
                    pointer,
                    concrete,
                    object,
                    mutable,
                } => {
                    let mapped_pointer = changed(pointer, subst_ty, mapper);
                    let mapped_concrete = subst_ty(*concrete);
                    let mapped_object = subst_ty(*object);
                    (mapped_pointer.is_some()
                        || mapped_concrete != *concrete
                        || mapped_object != *object)
                        .then(|| Value::DynPointer {
                            pointer: mapped_pointer.map_or_else(|| pointer.clone(), Arc::new),
                            concrete: mapped_concrete,
                            object: mapped_object,
                            mutable: *mutable,
                        })
                }
                Value::Uninit(ty) => {
                    let mapped = subst_ty(*ty);
                    (mapped != *ty).then_some(Value::Uninit(mapped))
                }
                Value::ByteFill { ty, byte } => {
                    let mapped = subst_ty(*ty);
                    (mapped != *ty).then_some(Value::ByteFill {
                        ty: mapped,
                        byte: *byte,
                    })
                }
                Value::Memory { ty, bytes } => {
                    let mapped_ty = subst_ty(*ty);
                    let mut relocations = None;
                    for (&offset, reloc) in &bytes.relocations {
                        let mapped_reloc_ty = subst_ty(reloc.ty);
                        let mapped_value = changed(&reloc.value, subst_ty, mapper);
                        if mapped_reloc_ty != reloc.ty || mapped_value.is_some() {
                            let map = relocations.get_or_insert_with(|| bytes.relocations.clone());
                            let entry = map.get_mut(&offset).expect("relocation offset present");
                            entry.ty = mapped_reloc_ty;
                            if let Some(value) = mapped_value {
                                entry.value = Arc::new(value);
                            }
                        }
                    }
                    if mapped_ty == *ty && relocations.is_none() {
                        None
                    } else {
                        let bytes = if let Some(relocations) = relocations {
                            let mut cloned = (**bytes).clone();
                            cloned.relocations = relocations;
                            Arc::new(cloned)
                        } else {
                            bytes.clone()
                        };
                        Some(Value::Memory {
                            ty: mapped_ty,
                            bytes,
                        })
                    }
                }
                _ => None,
            }
        }
        changed(self, subst_ty, mapper).unwrap_or_else(|| self.clone())
    }

    /// Unit and fieldless aggregates share one empty allocation.
    pub fn unit() -> Self {
        Self::Aggregate(Self::empty_fields())
    }

    /// The record shared by constant and runtime `Location::caller`.
    pub fn caller_location(path: &str, line: usize, column: usize) -> Self {
        // The visible path omits the terminator. `file_as_c_str` uses the
        // same allocation, including the terminator.
        let len = path.len() as u64;
        let bytes = path
            .bytes()
            .chain(std::iter::once(0))
            .map(|byte| Self::Int {
                bits: u128::from(byte),
                ty: IntTy::U8,
            })
            .collect();
        let source = Ty::new(TyKind::Ref(
            flux_ty::Mutability::Not,
            Ty::array(Ty::int(IntTy::U8), len + 1),
        ));
        let target = Ty::new(TyKind::Ref(flux_ty::Mutability::Not, Ty::new(TyKind::Str)));
        Self::Aggregate(Arc::new([
            Self::PointerOffset {
                pointer: Arc::new(Self::Ref(Arc::new(Self::Aggregate(bytes)))),
                source,
                offset: 0,
                target,
                len: Some(len),
            },
            Self::Int {
                bits: line as u128,
                ty: IntTy::U32,
            },
            Self::Int {
                bits: column as u128,
                ty: IntTy::U32,
            },
        ]))
    }

    pub(super) fn empty_fields() -> Arc<[Value]> {
        static EMPTY: LazyLock<Arc<[Value]>> = LazyLock::new(Arc::default);
        Arc::clone(&EMPTY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalError {
    pub range: TextRange,
    pub message: String,
    /// The error is another constant's, which reports it itself.
    pub nested: bool,
    /// A cycle back to this discriminant's constant, which reports it
    /// once, at its value, as rustc does.
    pub cycle: Option<ConstId>,
}

/// The values of constants: of those without generic parameters by
/// item, and of the instances of others that code without generic
/// parameters names.
#[derive(Debug, Default, Clone)]
pub struct ConstValues {
    pub items: ArenaMap<flux_hir::Const, Value>,
    pub instances: FxHashMap<ConstInstance, Value>,
    pub(crate) deferred: crate::flib::DeferredValues,
}

impl ConstValues {
    pub(crate) fn contains_item(&self, id: ConstId) -> bool {
        self.items.contains(id) || self.deferred.contains(id)
    }

    /// Reads a checked value, loading its indexed archive records on first use.
    pub fn get_checked(
        &self,
        id: ConstId,
        args: GenericArgs,
        items: &ItemTree,
        sigs: &Signatures,
    ) -> Result<Option<&Value>, flux_hir::flib::Error> {
        if let Some(value) = self.get(id, args) {
            return Ok(Some(value));
        }
        if args.is_empty() {
            return self.deferred.get(id, items, sigs);
        }
        Ok(None)
    }

    /// The value of constant `id` with generic arguments `args`, if it
    /// was evaluated.
    pub fn get(&self, id: ConstId, args: GenericArgs) -> Option<&Value> {
        if args.is_empty() {
            self.items.get(id)
        } else {
            self.instances.get(&ConstInstance { konst: id, args })
        }
    }
}

/// Physical source-field index for repeated typed reads. Sorting once avoids
/// rescanning every field for each element of a reinterpreted aggregate.
pub(super) struct MemoryField {
    pub(super) at: u64,
    pub(super) end: u64,
    pub(super) index: u32,
    pub(super) ty: Ty,
}

/// Identity of readonly frame storage. Kept separate from copied value data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalOrigin {
    pub(super) token: u64,
    pub(super) mutable: bool,
}

#[derive(Default)]
pub(super) struct BorrowOrigin {
    pub(super) interior: bool,
}

#[cfg(test)]
pub(super) fn read(
    locals: &[Option<Value>],
    place: &Place,
    range: TextRange,
) -> Result<Value, EvalError> {
    read_with_origin(locals, place, range, &mut BorrowOrigin::default())
}

#[cfg(test)]
pub(super) fn read_with_origin(
    locals: &[Option<Value>],
    place: &Place,
    range: TextRange,
    origin: &mut BorrowOrigin,
) -> Result<Value, EvalError> {
    let value = locals[place.local.index()]
        .as_ref()
        .ok_or_else(|| error(range, "use of an uninitialized value".to_owned()))?;
    project_with_origin(locals, value, &place.projection, range, origin)
}

/// The part of `value` at `projection`, whose indices are in `locals`.
#[cfg(test)]
pub(super) fn project(
    locals: &[Option<Value>],
    value: &Value,
    projection: &[ProjectionElem],
    range: TextRange,
) -> Result<Value, EvalError> {
    project_with_origin(
        locals,
        value,
        projection,
        range,
        &mut BorrowOrigin::default(),
    )
}

/// Preserve origin whenever a projection dereferences interior-mutable
/// temporary storage, including references nested in aggregates or references.
#[cfg(test)]
pub(super) fn project_with_origin(
    locals: &[Option<Value>],
    value: &Value,
    projection: &[ProjectionElem],
    range: TextRange,
    origin: &mut BorrowOrigin,
) -> Result<Value, EvalError> {
    let mut reader = |_: &Value, _: ProjectionRead, range| Err(unsupported_view(range));
    project_with_reader(locals, value, projection, range, origin, &mut reader)
}

pub(super) enum ProjectionRead {
    Pointer(Ty, Ty),
    UnionField { field: u32, remaining: usize },
}

pub(super) type ViewReader<'a> =
    dyn FnMut(&Value, ProjectionRead, TextRange) -> Result<Value, EvalError> + 'a;

pub(super) fn project_with_reader(
    locals: &[Option<Value>],
    mut value: &Value,
    projection: &[ProjectionElem],
    range: TextRange,
    origin: &mut BorrowOrigin,
    reader: &mut ViewReader<'_>,
) -> Result<Value, EvalError> {
    for (k, elem) in projection.iter().enumerate() {
        value = match (elem, value) {
            (
                ProjectionElem::Field(i),
                Value::Aggregate(fields) | Value::Variant { fields, .. },
            ) => &fields[*i as usize],
            (ProjectionElem::Field(i), Value::Union { field, value }) if i == field => value,
            (
                ProjectionElem::Field(field),
                Value::Union { .. } | Value::UnionBytes(_) | Value::Memory { .. },
            ) => {
                let field = reader(
                    value,
                    ProjectionRead::UnionField {
                        field: *field,
                        remaining: projection.len() - k,
                    },
                    range,
                )?;
                return project_with_reader(
                    locals,
                    &field,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            (ProjectionElem::Index(local), Value::Aggregate(elements)) => {
                &elements[index(locals, *local, range)?]
            }
            (
                &ProjectionElem::ConstantIndex {
                    offset, from_end, ..
                },
                Value::Aggregate(elements),
            ) => &elements[constant_index(elements.len(), offset, from_end)],
            // A new array of the elements, projected further.
            (&ProjectionElem::Subslice { from, to, from_end }, Value::Aggregate(elements)) => {
                let end = if from_end {
                    elements.len() - to as usize
                } else {
                    to as usize
                };
                let part = Value::Aggregate(elements[from as usize..end].into());
                return project_with_reader(
                    locals,
                    &part,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            // An element needs none of the others.
            (
                ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. },
                Value::ByteFill { ty, byte },
            ) if let TyKind::Array(element, _) = ty.kind() => {
                let element = Value::ByteFill {
                    ty: element,
                    byte: *byte,
                };
                return project_with_reader(
                    locals,
                    &element,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            (_, Value::Uninit(ty) | Value::ByteFill { ty, .. }) => {
                let expanded = reader(value, ProjectionRead::Pointer(*ty, *ty), range)?;
                return project_with_reader(
                    locals,
                    &expanded,
                    &projection[k..],
                    range,
                    origin,
                    reader,
                );
            }
            (ProjectionElem::Downcast(_), Value::Variant { .. }) => value,
            (ProjectionElem::Deref, pointer @ Value::FramePointer { ty, .. }) => {
                let source = Ty::raw_ptr(flux_ty::Mutability::Mut, *ty);
                let viewed = reader(pointer, ProjectionRead::Pointer(source, source), range)?;
                return project_with_reader(
                    locals,
                    &viewed,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            (ProjectionElem::Deref, Value::InteriorRef(pointee)) => {
                *origin = BorrowOrigin { interior: true };
                pointee
            }
            (ProjectionElem::Deref, Value::Ref(pointee)) => {
                *origin = BorrowOrigin::default();
                pointee
            }
            // A reference to a named constant stored in another
            // constant's value (`&[&ROUND]`): its value is read.
            (ProjectionElem::Deref, pointer @ (Value::Static(_) | Value::StaticPart { .. })) => {
                *origin = BorrowOrigin::default();
                let viewed = reader(
                    pointer,
                    ProjectionRead::Pointer(Ty::ERROR, Ty::ERROR),
                    range,
                )?;
                return project_with_reader(
                    locals,
                    &viewed,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            (ProjectionElem::Deref, offset @ Value::PointerOffset { target, .. }) => {
                let viewed = reader(offset, ProjectionRead::Pointer(*target, *target), range)?;
                return project_with_reader(
                    locals,
                    &viewed,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            (
                ProjectionElem::Deref,
                Value::PointerView {
                    pointer,
                    source,
                    target,
                },
            ) => {
                *origin = BorrowOrigin {
                    interior: matches!(**pointer, Value::InteriorRef(_)),
                };
                let viewed = reader(pointer, ProjectionRead::Pointer(*source, *target), range)?;
                return project_with_reader(
                    locals,
                    &viewed,
                    &projection[k + 1..],
                    range,
                    origin,
                    reader,
                );
            }
            _ => {
                return Err(error(
                    range,
                    "references in constants are not supported yet".to_owned(),
                ));
            }
        };
    }
    Ok(value.clone())
}

pub(super) fn write(
    evaluator: &mut Evaluator<'_>,
    locals: &mut [Option<Value>],
    place: &Place,
    new: Value,
    range: TextRange,
) -> Result<(), EvalError> {
    if place.projection.is_empty() {
        locals[place.local.index()] = Some(new);
        return Ok(());
    }
    // Most places have just a few projections; dynamic indices must be
    // read before mutably borrowing the destination's local.
    let mut inline = [0; 16];
    let mut spill = Vec::new();
    let indices = if place.projection.len() <= inline.len() {
        &mut inline[..place.projection.len()]
    } else {
        spill.resize(place.projection.len(), 0);
        &mut spill[..]
    };
    for (elem, i) in place.projection.iter().zip(indices.iter_mut()) {
        if let ProjectionElem::Index(local) = elem {
            *i = index(locals, *local, range)?;
        }
    }
    if place
        .projection
        .iter()
        .any(|e| matches!(e, ProjectionElem::Subslice { .. }))
    {
        return Err(error(
            range,
            "writing a slice pattern's rest in constants is not supported yet".to_owned(),
        ));
    }
    let slot = &mut locals[place.local.index()];
    let mut value = slot
        .as_mut()
        .ok_or_else(|| error(range, "use of an uninitialized value".to_owned()))?;
    let mut projections = place.projection.iter().zip(indices.iter()).peekable();
    while let Some((elem, &i)) = projections.next() {
        if projections.peek().is_none()
            && let Value::Memory { ty, .. } = value
            && let TyKind::Array(element, len) = ty.kind()
            && let Some(len) = len.as_usize()
        {
            let index = match *elem {
                ProjectionElem::Index(_) => Some(i as u64),
                ProjectionElem::ConstantIndex {
                    offset, from_end, ..
                } => Some(constant_index(len as usize, offset, from_end) as u64),
                _ => None,
            };
            if let Some(index) = index {
                let ty = *ty;
                let offset = index * evaluator.view_layout(element, range)?.size;
                return evaluator.overwrite_bytes(value, ty, offset, &new, element, range);
            }
        }
        if let Value::ByteFill { ty, byte } = *value {
            *value = evaluator.expand_byte_fill(ty, byte, range)?;
        }
        value = match (elem, value) {
            (
                ProjectionElem::Field(i),
                Value::Aggregate(fields) | Value::Variant { fields, .. },
            ) => &mut Arc::make_mut(fields)[*i as usize],
            (
                ProjectionElem::Field(_),
                Value::Union { .. } | Value::UnionBytes(_) | Value::Memory { .. },
            ) => {
                return Err(error(
                    range,
                    "writing union fields in constants is not supported yet".into(),
                ));
            }
            (ProjectionElem::Index(_), Value::Aggregate(elements)) => {
                &mut Arc::make_mut(elements)[i]
            }
            (
                &ProjectionElem::ConstantIndex {
                    offset, from_end, ..
                },
                Value::Aggregate(elements),
            ) => {
                let at = constant_index(elements.len(), offset, from_end);
                &mut Arc::make_mut(elements)[at]
            }
            (ProjectionElem::Downcast(_), value @ Value::Variant { .. }) => value,
            _ => {
                return Err(error(
                    range,
                    "references in constants are not supported yet".to_owned(),
                ));
            }
        };
    }
    *value = new;
    Ok(())
}

/// `l op r`; an error message if it would overflow or divide by zero.
pub fn binary(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    if let Some(value) = float_binary(op, l, r) {
        return Ok(value);
    }
    let (lb, rb, ty) = match (l, r) {
        (Value::Bool(a), Value::Bool(b)) => {
            let value = match op {
                BinOp::BitAnd => *a & *b,
                BinOp::BitOr => *a | *b,
                BinOp::BitXor => *a ^ *b,
                BinOp::Eq => a == b,
                BinOp::Ne => a != b,
                BinOp::Lt => !*a & *b,
                BinOp::Le => a <= b,
                BinOp::Gt => *a & !*b,
                BinOp::Ge => a >= b,
                _ => unreachable!("type checking allows no other `bool` operations"),
            };
            return Ok(Value::Bool(value));
        }
        (Value::Aggregate(a), Value::Aggregate(b)) if a.is_empty() && b.is_empty() => {
            let equal = matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge);
            return Ok(Value::Bool(equal));
        }
        (Value::Int { bits: a, ty }, Value::Int { bits: b, .. }) => (*a, *b, *ty),
        _ => unreachable!("operands of the same type"),
    };
    let signed = ty.is_signed();
    let (a, b) = (sign_extend(lb, ty), sign_extend(rb, ty));
    let int = |value: i128| Value::Int {
        bits: truncate(value as u128, ty),
        ty,
    };
    let overflow = |sym: &str| {
        format!(
            "attempt to compute `{} {sym} {}`, which would overflow",
            show(l),
            show(r)
        )
    };
    // The exact result, to compare against the type's range.
    let fits = |exact: Option<i128>, exact_unsigned: Option<u128>| {
        if signed {
            exact.filter(|&v| v >= min_value(ty) && v <= max_value(ty))
        } else {
            exact_unsigned.filter(|&v| v <= ty.max()).map(|v| v as i128)
        }
    };
    let (ua, ub) = (lb, truncate(rb, ty));
    let value = match op {
        BinOp::Add => fits(a.checked_add(b), ua.checked_add(ub)).ok_or_else(|| overflow("+"))?,
        BinOp::Sub => fits(a.checked_sub(b), ua.checked_sub(ub)).ok_or_else(|| overflow("-"))?,
        BinOp::Mul => fits(a.checked_mul(b), ua.checked_mul(ub)).ok_or_else(|| overflow("*"))?,
        BinOp::Div | BinOp::Rem => {
            if b == 0 {
                return Err(match op {
                    BinOp::Div => format!("attempt to divide `{}` by zero", show(l)),
                    _ => format!(
                        "attempt to calculate the remainder of `{}` with a divisor of zero",
                        show(l)
                    ),
                });
            }
            if signed && a == min_value(ty) && b == -1 {
                return Err(overflow(if op == BinOp::Div { "/" } else { "%" }));
            }
            match (op, signed) {
                (BinOp::Div, true) => a / b,
                (BinOp::Div, false) => (ua / ub) as i128,
                (_, true) => a % b,
                (_, false) => (ua % ub) as i128,
            }
        }
        BinOp::Shl | BinOp::Shr => {
            // The amount may have any integer type.
            let amount = match r {
                Value::Int { bits, ty } => sign_extend(*bits, *ty),
                _ => unreachable!("shift amounts are integers"),
            };
            if amount < 0 || amount >= i128::from(ty.bits()) {
                let way = if op == BinOp::Shl { "left" } else { "right" };
                return Err(format!(
                    "attempt to shift {way} by `{}`, which would overflow",
                    show(r)
                ));
            }
            match (op, signed) {
                (BinOp::Shl, _) => (ua << amount) as i128,
                (_, true) => a >> amount,
                (_, false) => (ua >> amount) as i128,
            }
        }
        BinOp::BitAnd => (ua & ub) as i128,
        BinOp::BitOr => (ua | ub) as i128,
        BinOp::BitXor => (ua ^ ub) as i128,
        BinOp::Eq => return Ok(Value::Bool(a == b)),
        BinOp::Ne => return Ok(Value::Bool(a != b)),
        BinOp::Lt => return Ok(Value::Bool(if signed { a < b } else { ua < ub })),
        BinOp::Le => return Ok(Value::Bool(if signed { a <= b } else { ua <= ub })),
        BinOp::Gt => return Ok(Value::Bool(if signed { a > b } else { ua > ub })),
        BinOp::Ge => return Ok(Value::Bool(if signed { a >= b } else { ua >= ub })),
    };
    Ok(int(value))
}

/// `l op r` with flux's run-time semantics: arithmetic wraps and shift
/// amounts are masked; only division by zero is an error.
pub fn wrapping_binary(op: BinOp, l: &Value, r: &Value) -> Result<Value, String> {
    let (Value::Int { bits: a, ty }, Value::Int { bits: b, ty: rty }) = (l, r) else {
        return binary(op, l, r);
    };
    let (a, b, ty) = (*a, *b, *ty);
    let int = |bits: u128| Value::Int {
        bits: truncate(bits, ty),
        ty,
    };
    Ok(match op {
        BinOp::Add => int(a.wrapping_add(b)),
        BinOp::Sub => int(a.wrapping_sub(b)),
        BinOp::Mul => int(a.wrapping_mul(b)),
        BinOp::Shl | BinOp::Shr => {
            let amount = (truncate(b, *rty) % u128::from(ty.bits())) as u32;
            let amount_value = Value::Int {
                bits: u128::from(amount),
                ty: IntTy::U32,
            };
            return binary(op, l, &amount_value);
        }
        BinOp::Div | BinOp::Rem
            if ty.is_signed() && a == min_bits(ty) && sign_extend(b, ty) == -1 =>
        {
            // `MIN / -1` wraps to `MIN`, and `MIN % -1` is 0.
            if op == BinOp::Div { int(a) } else { int(0) }
        }
        _ => return binary(op, l, r),
    })
}

/// A value as rustc writes it in messages: `5_i32`, `-1_i8`, `i32::MAX`,
/// `u8::MAX`.
pub fn show(value: &Value) -> String {
    match *value {
        Value::Uninit(_) => "<uninit>".to_owned(),
        Value::ByteFill { byte: 0, .. } => "<zeroed>".to_owned(),
        Value::ByteFill { byte, .. } => format!("<filled with {byte:#04x}>"),
        Value::FramePointer { .. } => "<frame pointer>".to_owned(),
        Value::Float { bits, ty } => match ty {
            flux_ty::FloatTy::F32 => format!("{:?}_f32", f32::from_bits(bits as u32)),
            flux_ty::FloatTy::F64 => format!("{:?}_f64", f64::from_bits(bits)),
        },
        Value::Int { bits, ty } => {
            let name = ty.name();
            if bits == truncate(ty.max(), ty) {
                format!("{name}::MAX")
            } else if ty.is_signed() && bits == min_bits(ty) {
                format!("{name}::MIN")
            } else if ty.is_signed() {
                format!("{}_{name}", sign_extend(bits, ty))
            } else {
                format!("{bits}_{name}")
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Function(_) => "{function}".to_owned(),
        Value::DynPointer { .. } => "{trait object}".to_owned(),
        Value::Aggregate(_)
        | Value::Variant { .. }
        | Value::Union { .. }
        | Value::UnionBytes(_)
        | Value::Memory { .. } => "{aggregate}".to_owned(),
        Value::Static(_) | Value::StaticPart { .. } => "{static}".to_owned(),
        Value::RawAddr(address) => format!("0x{address:x}"),
        Value::PointerOffset {
            ref pointer,
            offset,
            ..
        } => format!("{}+{offset}", show(pointer)),
        Value::PointerView { ref pointer, .. } => show(pointer),
        Value::Ref(ref pointee) | Value::InteriorRef(ref pointee) => format!("&{}", show(pointee)),
    }
}

/// Evaluate a bit intrinsic on `bits`, which are already truncated to `ty`.
pub(super) fn integer_bits(intrinsic: flux_hir::Intrinsic, bits: u128, ty: IntTy) -> Value {
    let width = ty.bits();
    let count = match intrinsic {
        flux_hir::Intrinsic::Ctlz => bits.leading_zeros() - (128 - width),
        flux_hir::Intrinsic::Cttz => bits.trailing_zeros().min(width),
        flux_hir::Intrinsic::IsNonzero => return Value::Bool(bits != 0),
        flux_hir::Intrinsic::Ctpop => bits.count_ones(),
        _ => {
            let bits = bits.swap_bytes() >> (128 - width);
            return Value::Int { bits, ty };
        }
    };
    Value::Int {
        bits: u128::from(count),
        ty: IntTy::U32,
    }
}

/// Evaluate a one-argument float intrinsic.
pub(super) fn float_unary(
    intrinsic: flux_hir::Intrinsic,
    bits: u64,
    ty: flux_ty::FloatTy,
) -> Value {
    macro_rules! apply {
        ($x:expr) => {
            match intrinsic {
                flux_hir::Intrinsic::FloatSqrt => $x.sqrt(),
                flux_hir::Intrinsic::FloatAbs => $x.abs(),
                flux_hir::Intrinsic::FloatFloor => $x.floor(),
                flux_hir::Intrinsic::FloatCeil => $x.ceil(),
                flux_hir::Intrinsic::FloatTrunc => $x.trunc(),
                _ => $x.round_ties_even(),
            }
            .to_bits()
        };
    }
    let bits = match ty {
        flux_ty::FloatTy::F32 => u64::from(apply!(f32::from_bits(bits as u32))),
        flux_ty::FloatTy::F64 => apply!(f64::from_bits(bits)),
    };
    Value::Float { bits, ty }
}

fn mask(ty: IntTy) -> u128 {
    if ty.bits() == 128 {
        u128::MAX
    } else {
        (1u128 << ty.bits()) - 1
    }
}

pub fn truncate(bits: u128, ty: IntTy) -> u128 {
    bits & mask(ty)
}

pub fn sign_extend(bits: u128, ty: IntTy) -> i128 {
    let width = ty.bits();
    if !ty.is_signed() || width == 128 {
        return bits as i128;
    }
    let shift = 128 - width;
    ((bits << shift) as i128) >> shift
}

pub(super) fn min_bits(ty: IntTy) -> u128 {
    1u128 << (ty.bits() - 1)
}

pub(super) fn min_value(ty: IntTy) -> i128 {
    if ty.bits() == 128 {
        i128::MIN
    } else {
        -(1i128 << (ty.bits() - 1))
    }
}

pub(super) fn max_value(ty: IntTy) -> i128 {
    if ty.bits() == 128 {
        i128::MAX
    } else {
        (1i128 << (ty.bits() - 1)) - 1
    }
}

/// The text of `value`, a `str` behind references, if it is one.
pub(super) fn str_value(value: &Value) -> Option<String> {
    match value {
        Value::Ref(inner) => match &**inner {
            Value::Aggregate(bytes) => bytes
                .iter()
                .map(|b| match b {
                    Value::Int {
                        bits,
                        ty: IntTy::U8,
                    } => Some(*bits as u8),
                    _ => None,
                })
                .collect::<Option<Vec<u8>>>()
                .and_then(|bytes| String::from_utf8(bytes).ok()),
            inner @ Value::Ref(_) => str_value(inner),
            _ => None,
        },
        _ => None,
    }
}

/// The index a [`ProjectionElem::ConstantIndex`] names in `len` elements.
pub(super) fn constant_index(len: usize, offset: u32, from_end: bool) -> usize {
    if from_end {
        len - offset as usize
    } else {
        offset as usize
    }
}

/// Numeric casts use Rust's target-width rounding and saturating float-to-int rules.
pub(crate) fn float_cast(value: &Value, to: Ty) -> Option<Value> {
    use flux_ty::{FloatTy, IntTy};
    if let Some(target) = to.as_float() {
        macro_rules! convert {
            ($v:expr) => {
                match target {
                    FloatTy::F32 => u64::from(($v as f32).to_bits()),
                    FloatTy::F64 => ($v as f64).to_bits(),
                }
            };
        }
        let bits = match *value {
            Value::Float {
                bits,
                ty: FloatTy::F32,
            } => convert!(f32::from_bits(bits as u32)),
            Value::Float {
                bits,
                ty: FloatTy::F64,
            } => convert!(f64::from_bits(bits)),
            Value::Int { bits, ty } if ty.is_signed() => convert!(sign_extend(bits, ty)),
            Value::Int { bits, .. } => convert!(bits),
            _ => return None,
        };
        return Some(Value::Float { bits, ty: target });
    }
    let Value::Float { bits, ty } = *value else {
        return None;
    };
    let value = match ty {
        FloatTy::F32 => f64::from(f32::from_bits(bits as u32)),
        FloatTy::F64 => f64::from_bits(bits),
    };
    let target = to.as_int()?;
    let bits = match target {
        IntTy::I8 => (value as i8) as u128,
        IntTy::I16 => (value as i16) as u128,
        IntTy::I32 => (value as i32) as u128,
        IntTy::I64 | IntTy::Isize => (value as i64) as u128,
        IntTy::I128 => (value as i128) as u128,
        IntTy::U8 => (value as u8) as u128,
        IntTy::U16 => (value as u16) as u128,
        IntTy::U32 => (value as u32) as u128,
        IntTy::U64 | IntTy::Usize => (value as u64) as u128,
        IntTy::U128 => value as u128,
    };
    Some(Value::Int {
        bits: truncate(bits, target),
        ty: target,
    })
}

pub(super) fn float_binary(op: BinOp, l: &Value, r: &Value) -> Option<Value> {
    use flux_ty::FloatTy;
    let (&Value::Float { bits: a, ty }, &Value::Float { bits: b, ty: other }) = (l, r) else {
        return None;
    };
    assert_eq!(ty, other);
    macro_rules! calculate {
        ($a:expr, $b:expr) => {{
            let (a, b) = ($a, $b);
            let bits = match op {
                BinOp::Eq => return Some(Value::Bool(a == b)),
                BinOp::Ne => return Some(Value::Bool(a != b)),
                BinOp::Lt => return Some(Value::Bool(a < b)),
                BinOp::Le => return Some(Value::Bool(a <= b)),
                BinOp::Gt => return Some(Value::Bool(a > b)),
                BinOp::Ge => return Some(Value::Bool(a >= b)),
                BinOp::Add => (a + b).to_bits() as u64,
                BinOp::Sub => (a - b).to_bits() as u64,
                BinOp::Mul => (a * b).to_bits() as u64,
                BinOp::Div => (a / b).to_bits() as u64,
                BinOp::Rem => (a % b).to_bits() as u64,
                _ => unreachable!("typed float operation"),
            };
            Value::Float { bits, ty }
        }};
    }
    Some(match ty {
        FloatTy::F32 => calculate!(f32::from_bits(a as u32), f32::from_bits(b as u32)),
        FloatTy::F64 => calculate!(f64::from_bits(a), f64::from_bits(b)),
    })
}
