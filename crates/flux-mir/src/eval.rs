//! Constant evaluation: running a constant's MIR at compile time.
//!
//! A constant's value is computed by interpreting the MIR of its
//! initializer, and of any `const fn` it calls, so every expression form
//! works the same at compile time as at run time. Unlike run time,
//! arithmetic that overflows and division by zero are errors (E0080),
//! with rustc's messages: "attempt to compute `i32::MAX + 1_i32`, which
//! would overflow". An error inside a call is reported at the call in the
//! constant.
//!
//! An enum's discriminants written as expressions are anonymous
//! constants, evaluated as they are needed, as rustc does: a unit
//! variant's path cast to an integer needs that variant's only, while
//! making a value of the enum (which needs its layout) or a body that
//! matches on it needs them all, so a discriminant that needs those of
//! its own enum is a cycle (E0391).

use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use rustc_hash::{FxHashMap, FxHashSet};

use flux_arena::ArenaMap;
use flux_hir::{ConstId, FileId, FunctionId, ItemTree};
use flux_syntax::TextRange;
use flux_ty::{ConstInstance, GenericArgs, IntTy, Signatures, Ty, TyKind, subst_list};

use crate::{
    AggregateKind, AssertMessage, BinOp, Body, Constant, Operand, Place, ProjectionElem, Rvalue,
    StatementKind, TerminatorKind, UnOp,
};

pub(crate) mod bytes;
pub use bytes::Bytes;
mod copy;
mod frame_memory;
mod runtime;
pub use runtime::{Execution, execute};
mod zeroed;
use frame_memory::FrameAllocation;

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

fn project_static_value(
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
    /// The builder admits functions only inside immutable aggregates/references.
    pub fn map_functions(&self, mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance) -> Self {
        fn fields(
            values: &Arc<[Value]>,
            mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance,
        ) -> Option<Arc<[Value]>> {
            let (index, first) = values
                .iter()
                .enumerate()
                .find_map(|(i, value)| changed(value, mapper).map(|value| (i, value)))?;
            let mut out = values[..index].to_vec();
            out.push(first);
            out.extend(
                values[index + 1..]
                    .iter()
                    .map(|value| changed(value, mapper).unwrap_or_else(|| value.clone())),
            );
            Some(out.into())
        }
        fn changed(
            value: &Value,
            mapper: &impl Fn(flux_ty::Instance) -> flux_ty::Instance,
        ) -> Option<Value> {
            match value {
                Value::Function(instance) => {
                    let mapped = mapper(*instance);
                    (mapped != *instance).then_some(Value::Function(mapped))
                }
                Value::Aggregate(values) => fields(values, mapper).map(Value::Aggregate),
                Value::Union { field, value } => changed(value, mapper).map(|value| Value::Union {
                    field: *field,
                    value: Arc::new(value),
                }),
                Value::Variant {
                    strukt,
                    index,
                    fields: values,
                } => fields(values, mapper).map(|fields| Value::Variant {
                    strukt: *strukt,
                    index: *index,
                    fields,
                }),
                Value::Ref(value) => {
                    changed(value, mapper).map(|value| Value::Ref(Arc::new(value)))
                }
                _ => None,
            }
        }
        changed(self, mapper).unwrap_or_else(|| self.clone())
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

    fn empty_fields() -> Arc<[Value]> {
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

/// How deep constants may need others: rustc's query depth limit.
const CONST_DEPTH_LIMIT: usize = 128;

/// How many statements a constant may run before evaluation gives up;
/// rustc allows loops of millions of iterations.
const STEP_LIMIT: u64 = 50_000_000;
/// How deep the types evaluation walks may nest.
const DEPTH_LIMIT: u32 = 127;

thread_local! {
    /// How much of this thread's stack evaluation may use. Evaluation
    /// recurses, and constants that need others add up their frames.
    static STACK_BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(6 << 20) };
}

/// Runs `f` on a thread with a stack of `bytes`, for constants that need
/// deeper calls than the default stack holds.
pub fn with_stack<R: Send + 'static>(
    bytes: usize,
    f: impl FnOnce() -> R + Send + 'static,
) -> std::thread::Result<R> {
    std::thread::Builder::new()
        .name("main".to_owned())
        .stack_size(bytes)
        .spawn(move || {
            STACK_BUDGET.set(bytes - bytes / 4);
            f()
        })
        .expect("the system can start a thread")
        .join()
}
/// The most elements an array in a constant may have, each a value.
const MAX_ELEMENTS: u64 = 1 << 24;
/// From how many elements on an array of equal numbers is kept as a fill.
const MIN_FILL: u64 = 1 << 20;
/// The most elements a fill may have: code generation writes them all.
const MAX_FILL: u64 = 1 << 32;

/// Evaluates constants on demand, each instance once.
pub struct Evaluator<'a> {
    pub items: &'a ItemTree,
    pub sigs: &'a Signatures,
    pub functions: &'a ArenaMap<flux_hir::Function, Body>,
    pub consts: &'a ArenaMap<flux_hir::Const, Body>,
    /// Each constant's name, for messages.
    pub names: &'a dyn Fn(ConstId) -> String,
    values: FxHashMap<ConstInstance, Result<Value, EvalError>>,
    imported_provider: Option<&'a crate::imported::ImportedMir>,
    mir_provider: Option<&'a crate::FileMir>,
    imported_values: Option<&'a ConstValues>,
    imported_discriminants: Option<&'a crate::Discriminants>,
    in_progress: Vec<ConstInstance>,
    /// The promoted constants of each body being run, innermost last.
    promoted: Vec<&'a [Value]>,
    inline_constants: Vec<&'a [Body]>,
    inline_depth: u32,
    /// How deep calls in a constant may nest: the crate's recursion limit
    /// counts the constant's own frame too.
    depth_limit: u32,
    /// Where the outermost running frame is on this thread's stack.
    stack_base: usize,
    /// Cleared frame storage, reused after a call returns (including errors).
    frames: Vec<Vec<Option<Value>>>,
    arguments: Vec<Vec<Value>>,
    local_borrows: Vec<Vec<Option<LocalOrigin>>>,
    borrow_frames: Vec<Vec<Option<LocalOrigin>>>,
    frame_memory: FxHashMap<u64, FrameAllocation>,
    static_memory: FxHashMap<ConstId, Value>,
    frame_slots: Vec<Vec<(usize, u64)>>,
    next_borrow: u64,
    view_nodes: u64,
    view_layouts: FxHashMap<Ty, Rc<crate::layout::Layout>>,
    view_fields: FxHashMap<(Ty, u32), Rc<[MemoryField]>>,
    promotion_flags: FxHashMap<usize, Rc<[u8]>>,
    /// Every discriminant of the enums whose values were made or matched
    /// on, as bits.
    discriminants: FxHashMap<flux_hir::StructId, Result<Box<[u128]>, EvalError>>,
    /// The functions whose matches' enums have their discriminants.
    switched: FxHashSet<FunctionId>,
    /// The constants whose own value failed, in the order they did,
    /// with why: what [`Self::eval_instance`]'s callers report.
    pub failures: Vec<(ConstInstance, EvalError)>,
    /// The constants asked for that had no MIR, in order.
    pub unbuilt: Vec<ConstId>,
    /// The callees asked for that had no MIR, in order.
    pub(crate) unbuilt_functions: Vec<FunctionId>,
    steps: u64,
    runtime: Option<runtime::Runtime<'a>>,
}

impl<'a> Evaluator<'a> {
    pub fn new(
        items: &'a ItemTree,
        sigs: &'a Signatures,
        functions: &'a ArenaMap<flux_hir::Function, Body>,
        consts: &'a ArenaMap<flux_hir::Const, Body>,
        names: &'a dyn Fn(ConstId) -> String,
    ) -> Evaluator<'a> {
        Evaluator {
            items,
            sigs,
            functions,
            consts,
            names,
            values: FxHashMap::default(),
            imported_provider: None,
            mir_provider: None,
            imported_values: None,
            imported_discriminants: None,
            in_progress: Vec::new(),
            discriminants: FxHashMap::default(),
            switched: FxHashSet::default(),
            failures: Vec::new(),
            unbuilt: Vec::new(),
            unbuilt_functions: Vec::new(),
            steps: 0,
            runtime: None,
            promoted: Vec::new(),
            inline_constants: Vec::new(),
            inline_depth: 0,
            // An item tree without crates is a test's.
            depth_limit: (items.crates.last()).map_or(DEPTH_LIMIT, |own| {
                (own.recursion_limit.min(u32::MAX as usize) as u32).saturating_sub(1)
            }),
            stack_base: 0,
            frames: Vec::new(),
            arguments: Vec::new(),
            local_borrows: Vec::new(),
            borrow_frames: Vec::new(),
            frame_memory: FxHashMap::default(),
            static_memory: FxHashMap::default(),
            frame_slots: Vec::new(),
            next_borrow: 1,
            view_nodes: 0,
            view_layouts: FxHashMap::default(),
            view_fields: FxHashMap::default(),
            promotion_flags: FxHashMap::default(),
        }
    }

    /// Evaluate a closed inline expression when its enclosing function is used.
    /// A local evaluator borrows this context's immutable templates, so callers
    /// can also supply a substituted or generated MIR body with a shorter life.
    pub fn eval_inline_constant(
        &self,
        constant: &Body,
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let mut evaluator = Evaluator::new(
            self.items,
            self.sigs,
            self.functions,
            self.consts,
            self.names,
        );
        if let Some(provider) = self.imported_provider {
            evaluator = evaluator.with_provider(provider);
        } else if let Some(mir) = self.mir_provider {
            evaluator = evaluator.with_file_mir(mir);
        }
        if let (Some(values), Some(discriminants)) =
            (self.imported_values, self.imported_discriminants)
        {
            evaluator = evaluator.with_imported(values, discriminants);
        }
        evaluator.inline_value(constant, generics, range)
    }

    fn inline_value(
        &mut self,
        body: &'a Body,
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if self.inline_depth >= self.depth_limit {
            return Err(error(
                range,
                "reached the configured maximum number of stack frames".into(),
            ));
        }
        self.inline_depth += 1;
        // A promoted operand's arithmetic is its function's, which wraps.
        let checked = body.inherits_overflow_checks;
        let result = self
            .switched(body)
            .and_then(|()| self.run(body, Vec::new(), generics, self.inline_depth, checked, None))
            .and_then(|value| {
                let ty = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.locals[Body::RETURN].ty.subst(generics),
                );
                self.check_escaping_borrows(&value, ty, range)?;
                Ok(value)
            });
        self.inline_depth -= 1;
        result
    }

    /// The value of constant `id`, which has no generic parameters,
    /// evaluated if it was not already.
    pub fn eval_const(&mut self, id: ConstId) -> Result<Value, EvalError> {
        self.eval_instance(ConstInstance {
            konst: id,
            args: &[],
        })
    }

    /// The value of constant `c` with its generic arguments, which must
    /// be known types: a trait's for them is its `impl` block's, or the
    /// trait's default.
    pub fn eval_instance(&mut self, c: ConstInstance) -> Result<Value, EvalError> {
        let c = flux_solve::traits::resolve_const(self.items, self.sigs, c);
        if let Some(result) = self.values.get(&c) {
            return result.clone();
        }
        if let Some(values) = self.imported_values
            && let Some(value) = values
                .get_checked(c.konst, c.args, self.items, self.sigs)
                .map_err(|err| error(self.items.consts[c.konst].def_range, err.to_string()))?
        {
            return Ok(value.clone());
        }
        let Some(body) = self
            .consts
            .get(c.konst)
            .or_else(|| self.imported_provider?.konst(c.konst))
        else {
            self.unbuilt.push(c.konst);
            return Err(error(
                TextRange::default(),
                "constant without a value".to_owned(),
            ));
        };
        if self.in_progress.contains(&c) {
            let data = &self.items.consts[c.konst];
            if data.discriminant.is_some() {
                return Err(EvalError {
                    range: data.def_range,
                    message: format!(
                        "cycle detected when simplifying constant for the type system `{}`",
                        (self.names)(c.konst)
                    ),
                    nested: false,
                    cycle: Some(c.konst),
                });
            }
            let message = format!(
                "cycle detected when const-evaluating `{}`",
                (self.names)(c.konst)
            );
            return Err(error(TextRange::default(), message));
        }
        // `const A: u32 = W::<W<T>>::A;` needs ever more instances.
        if self.in_progress.len() >= CONST_DEPTH_LIMIT {
            return Err(error(
                TextRange::default(),
                "queries overflow the depth limit!".to_owned(),
            ));
        }
        self.in_progress.push(c);
        let steps = self.steps;
        let view_nodes = self.view_nodes;
        let unbuilt = self.unbuilt.len() + self.unbuilt_functions.len();
        self.steps = 0;
        self.view_nodes = 0;
        // A constant's own arithmetic is always checked.
        let result = self
            .switched(body)
            .and_then(|()| self.run(body, Vec::new(), c.args, 0, true, None))
            .and_then(|value| {
                self.check_escaping_borrows(
                    &value,
                    self.sigs.consts[c.konst].subst(c.args),
                    self.items.consts[c.konst].def_range,
                )?;
                Ok(value)
            });
        self.steps = steps;
        self.view_nodes = view_nodes;
        self.in_progress.pop();
        if let Err(e) = &result
            && !e.nested
            && e.cycle.is_none_or(|k| k == c.konst)
        {
            self.failures.push((c, e.clone()));
        }
        // A caller also needs to know which body is missing when it retries
        // type-level evaluation with more signatures available.
        if result.is_ok() || self.unbuilt.len() + self.unbuilt_functions.len() == unbuilt {
            self.values.insert(c, result.clone());
        }
        result
    }

    fn inline_interior(&self, value: &Value, ty: Ty) -> bool {
        self.inline_lang(value, ty, &["cell", "ref_cell", "unsafe_cell"])
    }

    fn inline_lang(&self, value: &Value, ty: Ty, langs: &[&str]) -> bool {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        if let TyKind::Adt(adt, _) = ty.kind()
            && langs
                .iter()
                .any(|lang| flux_solve::is_lang_struct(self.items, adt.strukt, lang))
        {
            return true;
        }
        match value {
            Value::Aggregate(fields) => {
                if let TyKind::Array(elem, _) | TyKind::Slice(elem) = ty.kind() {
                    fields.iter().any(|v| self.inline_lang(v, elem, langs))
                } else {
                    flux_solve::fields(self.sigs, ty).is_some_and(|types| {
                        fields
                            .iter()
                            .zip(types)
                            .any(|(v, &t)| self.inline_lang(v, t, langs))
                    })
                }
            }
            Value::Union { field, value } => flux_solve::fields(self.sigs, ty)
                .and_then(|types| types.get(*field as usize))
                .is_some_and(|&ty| self.inline_lang(value, ty, langs)),
            Value::Variant { index, fields, .. } => {
                flux_solve::variant_fields(self.sigs, ty, *index).is_some_and(|types| {
                    fields
                        .iter()
                        .zip(types)
                        .any(|(v, &t)| self.inline_lang(v, t, langs))
                })
            }
            _ => false,
        }
    }

    fn check_escaping_borrows(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
        match value {
            Value::FramePointer { .. } => return Err(error(range,
                "reference to local storage cannot escape constant evaluation".into())),

            Value::PointerOffset { pointer, source, target, .. } => {
                self.check_escaping_borrows(pointer,*source,range)?;
                if matches!(ty.kind(),TyKind::Ref(..)) { self.pointer_value(value,*target,ty,range)?; }
            }
            Value::PointerView { pointer, source, target } => {
                self.check_escaping_borrows(pointer, *source, range)?;
                if let TyKind::Ref(_, pointee) = ty.kind() {
                    // A cast cannot introduce mutable storage into an existing
                    // allocation. Ordinary static Cell field borrows retain
                    // their original type and do not need a PointerView.
                    if flux_solve::traits::has_interior_mutability(self.items, self.sigs, pointee) {
                        return Err(error(range, "references to reinterpreted interior-mutable storage in constants are not supported yet".into()));
                    }
                    self.pointer_value(pointer, *source, *target, range)?;
                }
            }
            Value::StaticPart{id,path}=>{
                if let TyKind::Ref(_,target)=ty.kind(){self.check_static_address(*id,path,target,range)?;}
            }
            Value::DynPointer { pointer, concrete, mutable, .. } => {
                let source = match ty.kind() {
                    TyKind::RawPtr(..) => Ty::raw_ptr(*mutable, *concrete),
                    _ => Ty::new(TyKind::Ref(*mutable, *concrete)),
                };
                self.check_escaping_borrows(pointer, source, range)?;
            }
            Value::InteriorRef(_) => return Err(error(range,
                "shared borrow of a temporary with interior mutability cannot escape constant evaluation".into())),
            Value::Ref(inner) => {
                let target = match ty.kind() {
                    TyKind::Ref(_, t) | TyKind::RawPtr(_, t) => t,
                    _ => Ty::ERROR,
                };
                if matches!(ty.kind(), TyKind::Ref(..)) && self.inline_interior(inner, target) {
                    return Err(error(range, "shared borrow of a temporary with interior mutability cannot escape constant evaluation".into()));
                }
                self.check_escaping_borrows(inner, target, range)?;
            }
            Value::Memory { bytes, .. } => {
                if bytes.has_partial_pointers() {
                    return Err(error(range, "encountered partial pointer in final value of constant".into()));
                }
                for (_, ty, value) in bytes.pointers() {
                    self.check_escaping_borrows(value, ty, range)?;
                }
            }
            Value::Union { field, value } => {
                let types = flux_solve::fields(self.sigs, ty).ok_or_else(|| unsupported_view(range))?;
                let ty = *types.get(*field as usize).ok_or_else(|| unsupported_view(range))?;
                self.check_escaping_borrows(value, ty, range)?;
            }
            Value::Aggregate(fields) => {
                let element = match ty.kind() {
                    TyKind::Array(elem, _) | TyKind::Slice(elem) => Some(elem),
                    _ => None,
                };
                let types = flux_solve::fields(self.sigs, ty);
                for (i, field) in fields.iter().enumerate() {
                    // A raw-pointer cast can erase the original aggregate
                    // type. Its stored borrow origins must still be checked.
                    let ty = element
                        .or_else(|| types.and_then(|types| types.get(i).copied()))
                        .unwrap_or(Ty::ERROR);
                    self.check_escaping_borrows(field, ty, range)?;
                }
            }
            Value::Variant { index, fields, .. } => {
                let types = flux_solve::variant_fields(self.sigs, ty, *index);
                for (i, field) in fields.iter().enumerate() {
                    let ty = types
                        .and_then(|types| types.get(i).copied())
                        .unwrap_or(Ty::ERROR);
                    self.check_escaping_borrows(field, ty, range)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Recover the allocation behind casts and offsets. Static projections
    /// become byte displacements in the original static, not new allocations.
    fn pointer_origin(
        &mut self,
        mut value: Value,
        mut source: Ty,
        range: TextRange,
    ) -> Result<(Value, Ty, u64), EvalError> {
        loop {
            match value {
                Value::PointerView {
                    pointer,
                    source: original,
                    ..
                } => {
                    value = (*pointer).clone();
                    source = original;
                }
                Value::DynPointer {
                    pointer, concrete, ..
                } => {
                    value = (*pointer).clone();
                    source = Ty::raw_ptr(flux_ty::Mutability::Not, concrete);
                }
                Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } => {
                    return Ok(((*pointer).clone(), source, offset));
                }
                Value::StaticPart { id, path } => {
                    let (offset, _) = self.static_path_layout(id, &path, range)?;
                    return Ok((
                        Value::Static(id),
                        Ty::raw_ptr(flux_ty::Mutability::Not, self.sigs.consts[id]),
                        offset,
                    ));
                }
                Value::Static(id) => {
                    return Ok((
                        value,
                        Ty::raw_ptr(flux_ty::Mutability::Not, self.sigs.consts[id]),
                        0,
                    ));
                }
                _ => return Ok((value, source, 0)),
            }
        }
    }

    fn allocation_type(
        &self,
        value: &Value,
        source: Ty,
        range: TextRange,
    ) -> Result<Ty, EvalError> {
        let ty = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
        if let Value::FramePointer { origin, ty, .. } = value {
            self.frame_allocation(*origin, range)?;
            return Ok(*ty);
        }
        let inner = match value {
            Value::Ref(value) | Value::InteriorRef(value) => Some(value),
            Value::Static(_) => None,
            _ => {
                return Err(error(
                    range,
                    "constant pointer offset requires an allocation".into(),
                ));
            }
        };
        Ok(match (ty.kind(), inner.map(|v| &**v)) {
            (TyKind::Slice(element), Some(value)) if let Some(len) = value.array_len() => {
                Ty::array(element, len)
            }
            (TyKind::Str | TyKind::CStr, Some(Value::Aggregate(elements))) => {
                Ty::array(Ty::int(IntTy::U8), elements.len() as u64)
            }
            _ => ty,
        })
    }

    fn pointer_distance(
        &mut self,
        pointer: Value,
        origin: Value,
        pointee: Ty,
        range: TextRange,
    ) -> Result<i64, EvalError> {
        let stride = self.view_layout(pointee, range)?;
        if !stride.exact || stride.size == 0 || stride.size > i64::MAX as u64 {
            return Err(error(
                range,
                "invalid layout for constant pointer distance".into(),
            ));
        }
        let ty = Ty::raw_ptr(flux_ty::Mutability::Not, pointee);
        let (pointer, source, offset) = self.pointer_origin(pointer, ty, range)?;
        let (origin, _, base) = self.pointer_origin(origin, ty, range)?;
        let same_allocation = match (&pointer, &origin) {
            (Value::RawAddr(lhs), Value::RawAddr(rhs)) if lhs == rhs => return Ok(0),
            (Value::Static(lhs), Value::Static(rhs)) => lhs == rhs,
            (Value::Ref(lhs), Value::Ref(rhs))
            | (Value::InteriorRef(lhs), Value::InteriorRef(rhs)) => Arc::ptr_eq(lhs, rhs),
            (Value::FramePointer { origin: lhs, .. }, Value::FramePointer { origin: rhs, .. }) => {
                lhs.token == rhs.token
            }
            _ => false,
        };
        if !same_allocation {
            return Err(error(
                range,
                "constant pointer distance requires the same allocation".into(),
            ));
        }
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        if !layout.exact || layout.size > i64::MAX as u64 || offset.max(base) > layout.size {
            return Err(error(
                range,
                "constant pointer distance is out of bounds".into(),
            ));
        }
        let bytes = offset as i64 - base as i64;
        let stride = stride.size as i64;
        if bytes % stride != 0 {
            return Err(error(
                range,
                "constant pointer distance is not a whole number of elements".into(),
            ));
        }
        Ok(bytes / stride)
    }

    fn pointer_offset(
        &mut self,
        value: Value,
        pointer_ty: Ty,
        count: i128,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let element = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        let layout = self.view_layout(element, range)?;
        if !layout.exact || layout.size > i64::MAX as u64 {
            return Err(error(
                range,
                "constant pointer element layout is not supported yet".into(),
            ));
        }
        let bytes = count
            .checked_mul(i128::from(layout.size))
            .filter(|n| i64::try_from(*n).is_ok())
            .ok_or_else(|| error(range, "constant pointer offset overflows isize".into()))?;
        // A zero displacement requires no allocation, including for null and
        // dangling raw addresses and arbitrary element counts on ZSTs.
        if bytes == 0 {
            return Ok(value);
        }
        let (pointer, source, current) = self.pointer_origin(value, pointer_ty, range)?;
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        let offset = i128::from(current) + bytes;
        if !layout.exact
            || layout.size > i64::MAX as u64
            || current > layout.size
            || offset < 0
            || offset > i128::from(layout.size)
        {
            return Err(error(
                range,
                "constant pointer offset is out of bounds".into(),
            ));
        }
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset: offset as u64,
            target: pointer_ty,
            len: None,
        })
    }

    fn pointer_is_null(&mut self, mut value: &Value, range: TextRange) -> Option<bool> {
        loop {
            match value {
                Value::RawAddr(address) => return Some(*address == 0),
                Value::Ref(_)
                | Value::InteriorRef(_)
                | Value::Static(_)
                | Value::StaticPart { .. }
                | Value::FramePointer { .. } => return Some(false),
                Value::PointerView { pointer, .. } | Value::DynPointer { pointer, .. } => {
                    value = pointer;
                }
                Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } => {
                    if *offset == 0 {
                        value = pointer;
                        continue;
                    }
                    // A wrapping offset outside its allocation has an address
                    // that cannot be determined until the allocation is placed.
                    let storage = self.allocation_type(pointer, *source, range).ok()?;
                    let layout = self.view_layout(storage, range).ok()?;
                    return (layout.exact && *offset <= layout.size).then_some(false);
                }
                _ => return None,
            }
        }
    }

    /// Preserves metadata independently of the allocation displacement.
    fn pointer_byte_offset(
        &mut self,
        value: Value,
        pointer_ty: Ty,
        count: i128,
        wrapping: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if count == 0 {
            return Ok(value);
        }
        if let Value::DynPointer {
            pointer,
            concrete,
            object,
            mutable,
        } = value
        {
            let pointer = self.pointer_byte_offset(
                (*pointer).clone(),
                Ty::raw_ptr(mutable, concrete),
                count,
                wrapping,
                range,
            )?;
            return Ok(Value::DynPointer {
                pointer: Arc::new(pointer),
                concrete,
                object,
                mutable,
            });
        }
        let pointee = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        if self.sigs.metadata(pointee) == flux_ty::Metadata::VTable {
            if let Value::PointerView {
                pointer, source, ..
            } = value
            {
                let shifted =
                    self.pointer_byte_offset((*pointer).clone(), source, count, wrapping, range)?;
                return Ok(pointer_view(shifted, source, pointer_ty));
            }
            return Err(unsupported_view(range));
        }
        let len = if self.sigs.metadata(pointee) == flux_ty::Metadata::Length {
            if !matches!(pointee.kind(), TyKind::Slice(_) | TyKind::Str) {
                return Err(unsupported_view(range));
            }
            Some(self.slice_pointer_len(&value, pointer_ty, range)?)
        } else {
            None
        };
        if wrapping {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            let offset = offset.wrapping_add(count as u64);
            if let Value::RawAddr(address) = pointer {
                let pointer = Value::RawAddr(address.wrapping_add(offset));
                return Ok(if len.is_some() {
                    Value::PointerOffset {
                        pointer: Arc::new(pointer),
                        source,
                        offset: 0,
                        target: pointer_ty,
                        len,
                    }
                } else {
                    pointer
                });
            }
            return Ok(Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: pointer_ty,
                len,
            });
        }
        let bytes = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(IntTy::U8));
        let shifted =
            self.pointer_offset(pointer_view(value, pointer_ty, bytes), bytes, count, range)?;
        let Value::PointerOffset {
            pointer,
            source,
            offset,
            ..
        } = shifted
        else {
            unreachable!("nonzero offset creates an allocation view")
        };
        Ok(Value::PointerOffset {
            pointer,
            source,
            offset,
            target: pointer_ty,
            len,
        })
    }

    fn slice_pointer_len(
        &self,
        value: &Value,
        pointer_ty: Ty,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        let pointee = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        let mut view = value;
        while let Value::PointerView { pointer, .. } = view {
            view = pointer;
        }
        match view {
            Value::PointerOffset { len: Some(len), .. } => Some(*len),
            Value::Ref(inner) | Value::InteriorRef(inner) => inner.array_len(),
            Value::Static(id) => self.sigs.consts[*id].array_len(),
            Value::StaticPart { id, path } => {
                static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
                    .and_then(Ty::array_len)
            }
            Value::FramePointer { ty, .. } => ty.array_len(),
            _ => pointee.array_len(),
        }
        .ok_or_else(|| unsupported_view(range))
    }

    /// A borrow of projected promoted storage keeps the allocation of its
    /// base. Copying the projected value would change pointer identity/bounds.
    fn projected_address(
        &mut self,
        value: Value,
        source_ty: Ty,
        projection: &[ProjectionElem],
        locals: &[Option<Value>],
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let mut ty = pointer_pointee(source_ty).ok_or_else(|| unsupported_view(range))?;
        let mut sequence_len = ty
            .array_len()
            .or_else(|| self.slice_pointer_len(&value, source_ty, range).ok());
        let (pointer, source, mut offset) = self.pointer_origin(value, source_ty, range)?;
        let mut variant = 0;
        let mut metadata = None;
        for p in projection {
            let delta = match *p {
                ProjectionElem::Downcast(v) => {
                    variant = v;
                    0
                }
                ProjectionElem::Field(i) => {
                    let layout = self.view_layout(ty, range)?;
                    if !layout.exact {
                        return Err(unsupported_view(range));
                    }
                    let at = layout.field_offset(variant, i);
                    let aggregate = ty;
                    ty = *flux_solve::variant_fields(self.sigs, ty, variant)
                        .and_then(|f| f.get(i as usize))
                        .ok_or_else(|| unsupported_view(range))?;
                    // A slice-tailed DST and its unsized field have the
                    // same element-count metadata, even through a cast.
                    if self.sigs.metadata(aggregate) != flux_ty::Metadata::Length
                        || self.sigs.metadata(ty) != flux_ty::Metadata::Length
                    {
                        sequence_len = ty.array_len();
                    }
                    variant = 0;
                    at
                }
                ProjectionElem::Index(i) => {
                    let i = index(locals, i, range)? as u64;
                    if sequence_len.is_none_or(|len| i >= len) {
                        return Err(error(range, "constant index is out of bounds".into()));
                    }
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    sequence_len = ty.array_len();
                    i.checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                ProjectionElem::ConstantIndex {
                    offset: i,
                    from_end,
                    ..
                } => {
                    let len = sequence_len.ok_or_else(|| unsupported_view(range))?;
                    let i = if from_end {
                        len.checked_sub(u64::from(i))
                    } else {
                        Some(u64::from(i))
                    }
                    .filter(|&i| i < len)
                    .ok_or_else(|| error(range, "constant index is out of bounds".into()))?;
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    sequence_len = ty.array_len();
                    i.checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                ProjectionElem::Subslice { from, to, from_end } => {
                    let len = sequence_len.ok_or_else(|| unsupported_view(range))?;
                    let end = if from_end {
                        len.checked_sub(u64::from(to))
                    } else {
                        Some(u64::from(to))
                    }
                    .filter(|&end| end <= len && u64::from(from) <= end)
                    .ok_or_else(|| error(range, "constant subslice is out of bounds".into()))?;
                    let element = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    metadata = Some(end - u64::from(from));
                    sequence_len = metadata;
                    ty = Ty::array(element, metadata.unwrap());
                    u64::from(from)
                        .checked_mul(self.view_layout(element, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                _ => return Err(unsupported_view(range)),
            };
            offset = offset
                .checked_add(delta)
                .ok_or_else(|| unsupported_view(range))?;
        }
        if self.is_runtime()
            && let Value::RawAddr(address) = pointer
            && let Some(pointee) = pointer_pointee(target)
        {
            if !self.sigs.is_unsized(pointee) && self.view_layout(pointee, range)?.size == 0 {
                return Ok(Value::RawAddr(address.wrapping_add(offset)));
            }
            if let Some(len) = sequence_len
                && match pointee.kind() {
                    TyKind::Slice(element) => {
                        len == 0 || self.view_layout(element, range)?.size == 0
                    }
                    TyKind::Str => len == 0,
                    _ => false,
                }
            {
                return Ok(Value::PointerOffset {
                    pointer: Arc::new(pointer),
                    source,
                    offset,
                    target,
                    len: Some(len),
                });
            }
        }
        let storage = self.allocation_type(&pointer, source, range)?;
        let layout = self.view_layout(storage, range)?;
        if !layout.exact || offset > layout.size {
            return Err(error(
                range,
                "constant pointer offset is out of bounds".into(),
            ));
        }
        if metadata.is_none()
            && pointer_pointee(target)
                .is_some_and(|pointee| self.sigs.metadata(pointee) == flux_ty::Metadata::Length)
        {
            metadata = sequence_len;
        }
        if pointer_pointee(target).is_some_and(|ty| self.sigs.is_unsized(ty)) && metadata.is_none()
        {
            return Err(unsupported_view(range));
        }
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset,
            target,
            len: metadata,
        })
    }

    /// The byte displacement within the static and whether it selects a union field.
    fn static_path_layout(
        &mut self,
        id: ConstId,
        path: &[StaticProjection],
        range: TextRange,
    ) -> Result<(u64, bool), EvalError> {
        let mut ty = self.sigs.consts[id];
        let mut offset = 0;
        let mut variant = 0;
        let mut union_field = false;
        for projection in path.iter() {
            ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
            let delta = match *projection {
                StaticProjection::Downcast(v) => {
                    variant = v;
                    0
                }
                StaticProjection::Field(field) => {
                    union_field |= matches!(ty.kind(), TyKind::Adt(adt, _) if self.sigs.unions.contains(&adt.strukt));
                    let delta = self.view_layout(ty, range)?.field_offset(variant, field);
                    ty = *flux_solve::variant_fields(self.sigs, ty, variant)
                        .and_then(|f| f.get(field as usize))
                        .ok_or_else(|| unsupported_view(range))?;
                    variant = 0;
                    delta
                }
                StaticProjection::Index(index) => {
                    ty = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    index
                        .checked_mul(self.view_layout(ty, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?
                }
                StaticProjection::Subslice { from, len } => {
                    let element = ty.sequence_elem().ok_or_else(|| unsupported_view(range))?;
                    let delta = from
                        .checked_mul(self.view_layout(element, range)?.size)
                        .ok_or_else(|| unsupported_view(range))?;
                    ty = Ty::array(element, len);
                    delta
                }
            };
            offset = u64::checked_add(offset, delta).ok_or_else(|| unsupported_view(range))?;
        }
        Ok((offset, union_field))
    }

    fn check_static_address(
        &mut self,
        id: flux_hir::ConstId,
        path: &[StaticProjection],
        target: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        let base = self.view_layout(self.sigs.consts[id], range)?.align;
        let (offset, union_field) = self.static_path_layout(id, path, range)?;
        let align = if offset == 0 {
            base
        } else {
            base.min(1u64 << offset.trailing_zeros())
        };
        if align < self.view_layout(target, range)?.align {
            return Err(error(
                range,
                "unaligned reference or pointer read in constant".into(),
            ));
        }
        if union_field {
            // Alignment cannot establish that this union field has a value.
            // Raw addresses may be formed without this validation, but a
            // reference or a typed read must prove the selected storage.
            let value = self.eval_const(id)?;
            let value = project_static_value(self, self.sigs.consts[id], value, path, range)?;
            let stored = static_path_type(self.items, self.sigs, self.sigs.consts[id], path)
                .ok_or_else(|| unsupported_view(range))?;
            self.initialized(&value, stored, range)?;
        }
        Ok(())
    }

    /// Read the value a cast pointer views, without changing its allocation.
    /// Validates a reference to a scalar sequence without materializing every element.
    fn validate_reference(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        range: TextRange,
    ) -> Result<(), EvalError> {
        if !self.validate_frame_sequence(pointer, target, range)? {
            self.pointer_value(pointer, source, target, range)?;
        }
        Ok(())
    }

    fn validate_frame_sequence(
        &mut self,
        pointer: &Value,
        target: Ty,
        range: TextRange,
    ) -> Result<bool, EvalError> {
        if let Value::PointerOffset {
            pointer: base,
            offset,
            len,
            ..
        } = pointer
            && let Value::FramePointer { origin, .. } = base.as_ref()
            && let Some(pointee) = pointer_pointee(target)
            && let Some(element) = pointee.sequence_elem()
            && (element.as_int().is_some() || element.as_float().is_some())
            && let Some(count) = pointee.array_len().or(*len)
        {
            let layout = self.view_layout(element, range)?;
            let allocation = self.frame_allocation(*origin, range)?;
            let storage_ty = allocation.ty;
            let Value::Memory { bytes, .. } = &allocation.value else {
                unreachable!("frame allocations use bytes");
            };
            let bytes = bytes.clone();
            let size = count
                .checked_mul(layout.size)
                .filter(|&size| {
                    offset
                        .checked_add(size)
                        .is_some_and(|end| end <= bytes.byte_len())
                })
                .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()))?;
            if self.allocation_align(base, storage_ty, range)? < layout.align
                || offset % layout.align != 0
            {
                return Err(error(
                    range,
                    "unaligned reference or pointer read in constant".into(),
                ));
            }
            if bytes.relocation_overlapping(*offset, size).is_none()
                && bytes.all_initialized(*offset, size)
            {
                return Ok(true);
            }
            // Use the typed read for failures to preserve the first element's diagnostic.
        }
        Ok(false)
    }

    fn pointer_value(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        self.pointer_value_at(pointer, source, target, None, range)
    }

    fn pointer_value_at(
        &mut self,
        pointer: &Value,
        source: Ty,
        target: Ty,
        alignment: Option<(u64, u64)>,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if let Value::PointerView {
            pointer,
            source,
            target: view,
        } = pointer
        {
            let target = if target == Ty::ERROR { *view } else { target };
            return self.pointer_value_at(pointer, *source, target, alignment, range);
        }
        if let Value::PointerOffset {
            pointer: base,
            source: allocation,
            offset,
            target: original,
            len,
        } = pointer
        {
            let target = if target == Ty::ERROR {
                *original
            } else {
                target
            };
            let to = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
            if self.is_runtime()
                && let (Value::RawAddr(address), Some(count), TyKind::Slice(element)) =
                    (base.as_ref(), *len, to.kind())
            {
                let layout = self.view_layout(element, range)?;
                let address = address.wrapping_add(*offset);
                if layout.size == 0
                    && !layout.uninhabited
                    && address != 0
                    && address % layout.align == 0
                {
                    return Ok(Value::ByteFill {
                        ty: Ty::array(element, count),
                        byte: 0,
                    });
                }
            }
            if *offset == 0
                && *len == Some(0)
                && let Value::RawAddr(address) = **base
                && (matches!(to.kind(), TyKind::Slice(_)) || (self.is_runtime() && to == Ty::STR))
                && address != 0
                && address % self.view_layout(to, range)?.align == 0
            {
                return Ok(Value::unit());
            }
            let from = self.allocation_type(base, *allocation, range)?;
            let (align, align_at) = match alignment {
                Some(alignment) => alignment,
                None => (self.view_layout(to, range)?.align, *offset),
            };
            if self.allocation_align(base, from, range)? < align || align_at % align != 0 {
                return Err(error(
                    range,
                    "unaligned reference or pointer read in constant".into(),
                ));
            }
            let stored = match base.as_ref() {
                Value::FramePointer { origin, .. } => {
                    self.frame_allocation(*origin, range)?.value.clone()
                }
                Value::Static(id) => self.static_value(*id, range)?,
                Value::Ref(value) if matches!(value.as_ref(), Value::Memory { .. }) => {
                    value.as_ref().clone()
                }
                _ => self.pointer_value(base, *allocation, *allocation, range)?,
            };
            let result = self.memory_view(&stored, from, *offset, to, *len, range, 0)?;
            if matches!(pointer_pointee(target).map(Ty::kind), Some(TyKind::Str))
                && str_value(&Value::Ref(Arc::new(result.clone()))).is_none()
            {
                return Err(error(range, "invalid utf-8 in constant reference".into()));
            }
            return Ok(result);
        }
        if self.is_runtime()
            && let Value::RawAddr(address) = pointer
        {
            let ty = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
            let layout = self.view_layout(ty, range)?;
            if *address == 0 {
                return Err(error(range, "null pointer dereference".into()));
            }
            if *address % layout.align != 0 {
                return Err(error(range, "misaligned read".into()));
            }
            if layout.size == 0 && !self.sigs.is_unsized(ty) {
                return self.zero_sized(ty, range);
            }
            return Err(error(
                range,
                "dereferencing a pointer without provenance".into(),
            ));
        }
        let value = match pointer {
            Value::FramePointer { origin, .. } => {
                self.frame_allocation(*origin, range)?.value.clone()
            }
            Value::Ref(value) | Value::InteriorRef(value) => (**value).clone(),
            Value::Static(_) | Value::StaticPart { .. } => {
                if let Value::StaticPart { id, path } = pointer
                    && let Some(target) = pointer_pointee(target)
                {
                    self.check_static_address(*id, path, target, range)?;
                }
                let value = match pointer {
                    Value::Static(id) => self.static_value(*id, range)?,
                    Value::StaticPart { id, path } => self.static_value_at(*id, path, range)?.0,
                    _ => unreachable!(),
                };
                let value = self.read_marker(value, range)?;
                // Read through a projection, with no view to check.
                if source == Ty::ERROR {
                    return Ok(value);
                }
                value
            }
            _ => return Err(unsupported_view(range)),
        };
        let mut from = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
        let to = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
        let mut metadata = None;
        // A wide pointer retains its original element-count metadata. The
        // structural value supplies that count, not an inferred byte length.
        if let Value::Aggregate(fields) = &value {
            let len = fields.len() as u64;
            from = match from.kind() {
                TyKind::Slice(elem) => Ty::array(elem, len),
                TyKind::Str | TyKind::CStr => Ty::array(Ty::int(IntTy::U8), len),
                _ => from,
            };
            if self
                .sigs
                .is_unsized(pointer_pointee(source).unwrap_or(Ty::ERROR))
            {
                metadata = Some(len);
            }
        }
        let stored = self.view_layout(from, range)?;
        let viewed = self.view_layout(to, range)?;
        if !stored.exact || self.allocation_align(pointer, from, range)? < viewed.align {
            return Err(unsupported_view(range));
        }
        let result = self.memory_view(&value, from, 0, to, metadata, range, 0)?;
        if matches!(pointer_pointee(target).map(Ty::kind), Some(TyKind::Str))
            && str_value(&Value::Ref(Arc::new(result.clone()))).is_none()
        {
            return Err(error(range, "invalid utf-8 in constant reference".into()));
        }
        Ok(result)
    }

    /// Interpret a length-metadata view without changing its allocation.
    /// Field offsets include the prefix before a struct's unsized tail.
    #[allow(clippy::too_many_arguments)]
    fn memory_view(
        &mut self,
        value: &Value,
        from: Ty,
        offset: u64,
        to: Ty,
        len: Option<u64>,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        match to.kind() {
            TyKind::Slice(element) => {
                let count = len.ok_or_else(|| unsupported_view(range))?;
                let ty = Ty::array(element, count);
                if self.is_runtime() {
                    let layout = self.view_layout(element, range)?;
                    if layout.size == 0
                        && !layout.uninhabited
                        && offset <= self.view_layout(from, range)?.size
                    {
                        return Ok(Value::ByteFill { ty, byte: 0 });
                    }
                }
                self.memory_value(value, from, offset, ty, range, depth + 1)
            }
            TyKind::CStr => {
                let count = len.ok_or_else(|| unsupported_view(range))?;
                let result = self.memory_value(
                    value,
                    from,
                    offset,
                    Ty::array(Ty::int(IntTy::U8), count),
                    range,
                    depth + 1,
                )?;
                let Value::Aggregate(bytes) = &result else {
                    return Err(unsupported_view(range));
                };
                if bytes.is_empty()
                    || bytes.iter().enumerate().any(|(index, byte)| {
                        !matches!(byte, Value::Int { bits, ty: IntTy::U8 }
                        if (*bits == 0) == (index + 1 == bytes.len()))
                    })
                {
                    return Err(error(
                        range,
                        "invalid nul-terminated constant reference".into(),
                    ));
                }
                Ok(result)
            }
            TyKind::Str => {
                let result = self.memory_value(
                    value,
                    from,
                    offset,
                    Ty::array(
                        Ty::int(IntTy::U8),
                        len.ok_or_else(|| unsupported_view(range))?,
                    ),
                    range,
                    depth + 1,
                )?;
                if str_value(&Value::Ref(Arc::new(result.clone()))).is_none() {
                    return Err(error(range, "invalid utf-8 in constant reference".into()));
                }
                Ok(result)
            }
            TyKind::Adt(..) if self.sigs.metadata(to) == flux_ty::Metadata::Length => {
                let len = len.ok_or_else(|| unsupported_view(range))?;
                let layout = self.view_layout(to, range)?;
                let start = offset;
                let end = self.length_view_end(to, start, len, range)?;
                let stored = self.view_layout(from, range)?;
                if !stored.exact || end > stored.size {
                    return Err(error(
                        range,
                        "constant pointer read is out of bounds".into(),
                    ));
                }
                let fields =
                    flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
                let crate::layout::Shape::Struct(offsets) = &layout.shape else {
                    return Err(unsupported_view(range));
                };
                if offsets.len() != fields.len() {
                    return Err(unsupported_view(range));
                }
                let mut values = Vec::with_capacity(fields.len());
                for (&field, &relative) in fields.iter().zip(offsets) {
                    let offset = start
                        .checked_add(relative)
                        .ok_or_else(|| unsupported_view(range))?;
                    values.push(self.memory_view(
                        value,
                        from,
                        offset,
                        field,
                        Some(len),
                        range,
                        depth + 1,
                    )?);
                }
                Ok(Value::Aggregate(values.into()))
            }
            _ => self.memory_value(value, from, offset, to, range, depth),
        }
    }

    /// Compute the whole DST extent, including padding after its tail. The
    /// metadata counts tail elements, independently of any fixed fields.
    fn length_view_end(
        &mut self,
        mut ty: Ty,
        start: u64,
        len: u64,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        let align = self.view_layout(ty, range)?.align;
        let mut prefix = 0_u64;
        for _ in 0..=DEPTH_LIMIT {
            let layout = self.view_layout(ty, range)?;
            if !layout.exact {
                return Err(unsupported_view(range));
            }
            let stride = match (&layout.shape, ty.kind()) {
                (crate::layout::Shape::Struct(offsets), TyKind::Adt(..)) => {
                    let (&offset, &tail) = offsets
                        .last()
                        .zip(flux_solve::fields(self.sigs, ty).and_then(|fields| fields.last()))
                        .ok_or_else(|| unsupported_view(range))?;
                    prefix = prefix
                        .checked_add(offset)
                        .ok_or_else(|| unsupported_view(range))?;
                    ty = tail;
                    continue;
                }
                (
                    crate::layout::Shape::Array { stride, .. },
                    TyKind::Slice(_) | TyKind::Str | TyKind::CStr,
                ) => *stride,
                _ => return Err(unsupported_view(range)),
            };
            return len
                .checked_mul(stride)
                .and_then(|bytes| prefix.checked_add(bytes))
                .and_then(|size| size.checked_add(align - 1))
                .and_then(|size| start.checked_add(size & !(align - 1)))
                .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()));
        }
        Err(unsupported_view(range))
    }

    /// Interpret initialized typed storage at a byte offset. Pointer values
    /// remain symbolic: their addresses are never converted to integer bits.
    fn memory_value(
        &mut self,
        value: &Value,
        from: Ty,
        offset: u64,
        to: Ty,
        range: TextRange,
        depth: u32,
    ) -> Result<Value, EvalError> {
        self.steps += 1;
        if self.steps > STEP_LIMIT && !self.is_runtime() {
            return Err(error(
                range,
                "constant evaluation is taking a long time".into(),
            ));
        }
        if depth > DEPTH_LIMIT {
            return Err(unsupported_view(range));
        }
        let from = flux_solve::traits::normalize(self.items, self.sigs, &[], from);
        let to = flux_solve::traits::normalize(self.items, self.sigs, &[], to);
        let stored = self.view_layout(from, range)?;
        let viewed = self.view_layout(to, range)?;
        if !stored.exact || !viewed.exact {
            return Err(unsupported_view(range));
        }
        if viewed.uninhabited {
            return Err(error(range, "invalid uninhabited constant value".into()));
        }
        let end = offset
            .checked_add(viewed.size)
            .filter(|&end| end <= stored.size)
            .ok_or_else(|| error(range, "constant pointer read is out of bounds".into()))?;
        if let Value::Memory { bytes, .. } = value {
            if offset == 0 && from == to && self.maybe_uninit_array(to) {
                return Ok(value.clone());
            }
            return self.decode_bytes(bytes, offset, to, range, depth);
        }
        if let Value::ByteFill { byte, .. } = *value {
            return self.decode_byte_fill(to, byte, range, depth);
        }
        if offset == 0 && from == to {
            let mut value = self.read_marker(value.clone(), range)?;
            self.materialize_storage(&mut value, to, range)?;
            self.initialized(&value, to, range)?;
            return Ok(value);
        }
        if let Value::UnionBytes(bytes) = value {
            let element = Ty::int(IntTy::U8);
            let ty = Ty::array(element, bytes.len() as u64);
            let value = Value::Aggregate(
                bytes
                    .iter()
                    .map(|&byte| Value::Int {
                        bits: u128::from(byte),
                        ty: IntTy::U8,
                    })
                    .collect(),
            );
            return self.memory_value(&value, ty, offset, to, range, depth + 1);
        }
        if let Value::Uninit(ty) = value {
            if self.maybe_uninit(*ty) && viewed.size == 0 {
                return self.zero_sized(to, range);
            }
            let expanded = self.expand_storage(*ty, range)?;
            return self.memory_value(&expanded, from, offset, to, range, depth + 1);
        }
        if offset == 0 && from.is_pointer() && to.is_pointer() {
            if matches!(to.kind(), TyKind::Ref(..)) {
                // An unbacked raw address cannot establish reference validity.
                if matches!(value, Value::RawAddr(_)) {
                    return Err(unsupported_view(range));
                }
                if matches!(to.kind(), TyKind::Ref(flux_ty::Mutability::Mut, _)) {
                    return Err(unsupported_view(range));
                }
            }
            return Ok(pointer_view(value.clone(), from, to));
        }
        if let Value::Union { field, value } = value {
            let fields =
                flux_solve::fields(self.sigs, from).ok_or_else(|| unsupported_view(range))?;
            let &ty = fields
                .get(*field as usize)
                .ok_or_else(|| unsupported_view(range))?;
            return self.memory_value(value, ty, offset, to, range, depth + 1);
        }
        if stored.size <= MAX_ELEMENTS
            && (matches!(stored.shape, crate::layout::Shape::Enum { .. })
                || matches!(viewed.shape, crate::layout::Shape::Enum { .. }))
        {
            return self.reinterpret_bytes(value, from, stored.size, offset, to, range);
        }
        let bits = match value {
            Value::Float { bits, .. } if from.as_float().is_some() => Some(u128::from(*bits)),
            Value::Int { bits, .. } if from.scalar_int().is_some() => Some(*bits),
            Value::Bool(b) if from == Ty::BOOL => Some(u128::from(*b)),
            Value::RawAddr(address) if from.is_pointer() => Some(u128::from(*address)),
            _ => None,
        };
        if let Some(bits) = bits
            && offset < 16
        {
            let bits = bits >> (offset * 8);
            if let Some(ty) = to.as_float() {
                return Ok(Value::Float {
                    bits: bits as u64
                        & if ty.bits() == 32 {
                            u32::MAX as u64
                        } else {
                            u64::MAX
                        },
                    ty,
                });
            }
            if matches!(to.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee)) {
                return Ok(Value::RawAddr(truncate(bits, IntTy::Usize) as u64));
            }
            if let Some(int) = to.scalar_int() {
                let bits = truncate(bits, int);
                if to == Ty::CHAR && char::from_u32(bits as u32).is_none() {
                    return Err(error(range, "invalid char in constant value".into()));
                }
                return Ok(Value::Int { bits, ty: int });
            }
            if to == Ty::BOOL {
                return match bits & 0xff {
                    0 => Ok(Value::Bool(false)),
                    1 => Ok(Value::Bool(true)),
                    _ => Err(error(range, "invalid bool in constant value".into())),
                };
            }
        }
        // Descend into a source field only when the complete read lies in
        // that field. Padding and reads spanning unrelated fields are not
        // synthesized as initialized bytes.
        match value {
            Value::Aggregate(fields) if matches!(from.kind(), TyKind::Array(..)) => {
                let elem = from.sequence_elem().unwrap();
                let stride = self.view_layout(elem, range)?.size;
                if let Some(index) = offset.checked_div(stride) {
                    let within = offset % stride;
                    if viewed.size <= stride - within
                        && let Some(field) = fields.get(index as usize)
                    {
                        return self.memory_value(field, elem, within, to, range, depth + 1);
                    }
                }
            }
            Value::Aggregate(fields) | Value::Variant { fields, .. } => {
                let variant = match value {
                    Value::Variant { index, .. } => *index,
                    _ => 0,
                };
                let index = self.memory_fields(from, variant, range)?;
                let next = index.partition_point(|field| field.at <= offset);
                if let Some(field) = next.checked_sub(1).and_then(|i| index.get(i))
                    && end <= field.end
                    && let Some(value) = fields.get(field.index as usize)
                {
                    return self.memory_value(
                        value,
                        field.ty,
                        offset - field.at,
                        to,
                        range,
                        depth + 1,
                    );
                }
            }
            _ => {}
        }
        if let TyKind::Adt(adt, _) = to.kind()
            && self.sigs.unions.contains(&adt.strukt)
        {
            let fields =
                flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
            for (field, &ty) in fields.iter().enumerate() {
                if matches!(ty.kind(), TyKind::Array(element, _) if element == Ty::int(IntTy::U8))
                    && self.view_layout(ty, range)?.size == viewed.size
                {
                    let value = self.memory_value(value, from, offset, ty, range, depth + 1)?;
                    return Ok(Value::Union {
                        field: field as u32,
                        value: Arc::new(value),
                    });
                }
            }
            // A union can contain byte patterns that are invalid for every
            // field. Validate a field only when the program reads it.
            let element = Ty::int(IntTy::U8);
            let ty = Ty::array(element, viewed.size);
            let Value::Aggregate(bytes) =
                self.memory_value(value, from, offset, ty, range, depth + 1)?
            else {
                return Err(unsupported_view(range));
            };
            let bytes = bytes
                .iter()
                .map(|value| match value {
                    Value::Int {
                        bits,
                        ty: IntTy::U8,
                    } => Ok(*bits as u8),
                    _ => Err(unsupported_view(range)),
                })
                .collect::<Result<Arc<[_]>, _>>()?;
            return Ok(Value::UnionBytes(bytes));
        }
        // Assemble a scalar only from individually initialized bytes. Reads
        // across padding or symbolic pointer relocations still fail.
        if viewed.size > 1
            && (to.scalar_int().is_some()
                || to.as_float().is_some()
                || matches!(to.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee)))
        {
            let mut bits = 0;
            for i in 0..viewed.size {
                let byte = self.memory_value(
                    value,
                    from,
                    offset + i,
                    Ty::int(IntTy::U8),
                    range,
                    depth + 1,
                )?;
                let Value::Int { bits: byte, .. } = byte else {
                    return Err(unsupported_view(range));
                };
                bits |= byte << (i * 8);
            }
            if let Some(ty) = to.as_float() {
                return Ok(Value::Float {
                    bits: bits as u64,
                    ty,
                });
            }
            if let Some(int) = to.scalar_int() {
                if to == Ty::CHAR && char::from_u32(bits as u32).is_none() {
                    return Err(error(range, "invalid char in constant value".into()));
                }
                return Ok(Value::Int {
                    bits: truncate(bits, int),
                    ty: int,
                });
            }
            return Ok(Value::RawAddr(bits as u64));
        }
        match to.kind() {
            TyKind::Array(elem, len) => {
                let len = len
                    .as_usize()
                    .filter(|&len| len <= MAX_ELEMENTS)
                    .ok_or_else(|| unsupported_view(range))?;
                let stride = self.view_layout(elem, range)?.size;
                self.charge_view(len, range)?;
                let mut fields = Vec::with_capacity(len as usize);
                for i in 0..len {
                    fields.push(self.memory_value(
                        value,
                        from,
                        offset + stride * i,
                        elem,
                        range,
                        depth + 1,
                    )?);
                }
                Ok(Value::Aggregate(fields.into()))
            }
            TyKind::Tuple(_) | TyKind::Adt(..) => {
                let types =
                    flux_solve::fields(self.sigs, to).ok_or_else(|| unsupported_view(range))?;
                if matches!(to.kind(), TyKind::Adt(adt, _) if flux_solve::variants(self.sigs, to).is_some() || self.sigs.unions.contains(&adt.strukt))
                {
                    return Err(unsupported_view(range));
                }
                self.charge_view(types.len() as u64, range)?;
                let mut fields = Vec::with_capacity(types.len());
                for (i, &ty) in types.iter().enumerate() {
                    fields.push(self.memory_value(
                        value,
                        from,
                        offset + viewed.field_offset(0, i as u32),
                        ty,
                        range,
                        depth + 1,
                    )?);
                }
                self.validate_lang_value(to, &fields, range)?;
                Ok(Value::Aggregate(fields.into()))
            }
            _ => Err(unsupported_view(range)),
        }
    }

    fn charge_view(&mut self, fields: u64, range: TextRange) -> Result<(), EvalError> {
        if self.is_runtime() && fields <= MAX_ELEMENTS {
            return Ok(());
        }
        self.view_nodes = self
            .view_nodes
            .checked_add(fields)
            .filter(|&nodes| nodes <= MAX_ELEMENTS)
            .ok_or_else(|| {
                error(
                    range,
                    "constant pointer view has too many fields to evaluate".into(),
                )
            })?;
        Ok(())
    }

    fn view_layout(
        &mut self,
        ty: Ty,
        range: TextRange,
    ) -> Result<Rc<crate::layout::Layout>, EvalError> {
        let ty = if ty.has_aliases() {
            flux_solve::traits::normalize(self.items, self.sigs, &[], ty)
        } else {
            ty
        };
        if let Some(layout) = self.view_layouts.get(&ty) {
            return Ok(layout.clone());
        }
        let layout = Rc::new(self.layout_of(ty, range)?);
        self.view_layouts.insert(ty, layout.clone());
        Ok(layout)
    }

    fn memory_fields(
        &mut self,
        ty: Ty,
        variant: u32,
        range: TextRange,
    ) -> Result<Rc<[MemoryField]>, EvalError> {
        if let Some(index) = self.view_fields.get(&(ty, variant)) {
            return Ok(index.clone());
        }
        let layout = self.view_layout(ty, range)?;
        let types = flux_solve::variant_fields(self.sigs, ty, variant).unwrap_or_default();
        let mut fields = Vec::with_capacity(types.len());
        for (i, &ty) in types.iter().enumerate() {
            let at = layout.field_offset(variant, i as u32);
            let size = self.view_layout(ty, range)?.size;
            if size != 0 {
                let end = at
                    .checked_add(size)
                    .ok_or_else(|| unsupported_view(range))?;
                fields.push(MemoryField {
                    at,
                    end,
                    index: i as u32,
                    ty,
                });
            }
        }
        fields.sort_unstable_by_key(|field| field.at);
        let fields: Rc<[_]> = fields.into();
        self.view_fields.insert((ty, variant), fields.clone());
        Ok(fields)
    }

    fn validate_lang_fields(
        &mut self,
        strukt: flux_hir::StructId,
        fields: &[Value],
        range: TextRange,
    ) -> Result<(), EvalError> {
        let lang = |name| flux_solve::is_lang_struct(self.items, strukt, name);
        if lang("non_null")
            && fields
                .first()
                .and_then(|value| self.pointer_is_null(value, range))
                == Some(true)
        {
            return Err(error(range, "null pointer in `NonNull` constant".into()));
        }
        if (flux_ty::nonzero_integer(self.items, strukt).is_some() || lang("nonzero"))
            && matches!(fields.first(), Some(Value::Int { bits: 0, .. }))
        {
            let name = self.items.structs[strukt].name;
            return Err(error(range, format!("zero in `{name}` constant")));
        }
        if lang("alignment") {
            let Some(Value::Int { bits, .. }) = fields.first() else {
                return Err(unsupported_view(range));
            };
            if !bits.is_power_of_two() || *bits > (1u128 << 63) {
                return Err(error(range, "invalid alignment in constant value".into()));
            }
        }
        Ok(())
    }

    fn validate_lang_value(
        &mut self,
        ty: Ty,
        fields: &[Value],
        range: TextRange,
    ) -> Result<(), EvalError> {
        if let TyKind::Adt(adt, _) = ty.kind() {
            self.validate_lang_fields(adt.strukt, fields, range)?;
        }
        if !self.is_runtime()
            && let Some(pointee) = flux_solve::box_pointee(ty)
        {
            let layout = self.view_layout(pointee, range)?;
            // There is no const heap allocator here. A nonempty Box cannot
            // acquire ownership of promoted/read-only data by changing types.
            if !layout.exact || layout.size != 0 {
                return Err(unsupported_view(range));
            }
            let mut pointer = fields.first().ok_or_else(|| unsupported_view(range))?;
            while let Value::Aggregate(fields) = pointer {
                pointer = fields.first().ok_or_else(|| unsupported_view(range))?;
            }
            match pointer {
                Value::RawAddr(address) if *address != 0 && address % layout.align == 0 => {}
                Value::Ref(_) | Value::Static(_) | Value::StaticPart { .. } => {}
                Value::PointerView { source, .. } => {
                    let stored = pointer_pointee(*source).ok_or_else(|| unsupported_view(range))?;
                    let align = match stored.kind() {
                        TyKind::Slice(elem) => self.view_layout(elem, range)?.align,
                        TyKind::Str => 1,
                        _ => self.view_layout(stored, range)?.align,
                    };
                    if align < layout.align {
                        return Err(unsupported_view(range));
                    }
                }
                _ => return Err(unsupported_view(range)),
            }
        }
        Ok(())
    }

    /// Read-only expressions may be promoted; runtime inputs and mutable
    /// places must retain frame identity. The linear worklist also handles
    /// temporaries whose definitions are in later-numbered basic blocks.
    fn temporary_flags(&mut self, body: &Body) -> Rc<[u8]> {
        const PURE: u8 = 1;
        const EXTENDED: u8 = 2;
        const WRITTEN: u8 = 4;
        let key = std::ptr::from_ref(body) as usize;
        if let Some(flags) = self.promotion_flags.get(&key) {
            return flags.clone();
        }
        let n = body.locals.len();
        let mut flags = vec![0u8; n];
        let mut definitions = vec![None; n];
        let mut counts = vec![0u8; n];
        let mut type_calls = vec![false; n];
        let extended = body.owner.is_none() && body.upvars.is_none();
        if extended {
            for (id, decl) in body.locals.iter() {
                if decl.kind.is_temp() {
                    flags[id.index()] |= EXTENDED;
                }
            }
        }
        for block in body.blocks.values() {
            for statement in &block.statements {
                match &statement.kind {
                    StatementKind::Assign(place, value) => {
                        let i = place.local.index();
                        counts[i] = counts[i].saturating_add(1);
                        if place.projection.is_empty() {
                            definitions[i] = Some(value);
                        } else {
                            flags[i] |= WRITTEN;
                        }
                    }
                    StatementKind::StorageDead(local) => flags[local.index()] &= !EXTENDED,
                    _ => {}
                }
            }
            if let TerminatorKind::Call { func, dest, .. } = &block.terminator.kind {
                let i = dest.local.index();
                counts[i] = counts[i].saturating_add(1);
                type_calls[i] = dest.projection.is_empty() && self.is_type_intrinsic(*func);
            }
        }
        let mut pending = vec![0usize; n];
        let mut uses = vec![Vec::new(); n];
        let mut ready = Vec::new();
        for (local, decl) in body.locals.iter() {
            let i = local.index();
            if counts[i] > 1 {
                flags[i] |= WRITTEN;
            }
            if counts[i] != 1
                || flags[i] & WRITTEN != 0
                || !(decl.kind.is_temp() || matches!(decl.kind, crate::LocalKind::Static(_)))
            {
                continue;
            }
            let mut deps = Vec::new();
            let mut add_place = |place: &Place, deref: bool| {
                if !deref && place.projection.contains(&ProjectionElem::Deref) {
                    return false;
                }
                deps.push(place.local);
                for elem in place.projection.iter() {
                    if let ProjectionElem::Index(local) = elem {
                        deps.push(*local);
                    }
                }
                true
            };
            let mut add_operand = |operand: &Operand| match operand {
                Operand::Const(_) => true,
                Operand::Copy(place) | Operand::Move(place) => add_place(place, false),
            };
            let eligible = if type_calls[i] {
                true
            } else {
                match definitions[i] {
                    Some(
                        Rvalue::Use(op)
                        | Rvalue::UnaryOp(_, op)
                        | Rvalue::Cast(op, _)
                        | Rvalue::Unsize(op, _),
                    ) => add_operand(op),
                    Some(Rvalue::BinaryOp(_, a, b)) => add_operand(a) && add_operand(b),
                    Some(Rvalue::Aggregate(_, ops)) => ops.iter().all(&mut add_operand),
                    Some(Rvalue::Repeat(op, _)) => add_operand(op),
                    Some(Rvalue::Ref {
                        mutability: flux_ty::Mutability::Not,
                        place,
                        ..
                    }) => add_place(place, true),
                    Some(Rvalue::Len { place, .. })
                        if matches!(body.place_ty(place, self.sigs).kind(), TyKind::Array(..)) =>
                    {
                        true
                    }
                    Some(Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place)) => {
                        add_place(place, false)
                    }
                    _ => false,
                }
            };
            if !eligible {
                continue;
            }
            pending[i] = deps.len();
            if deps.is_empty() {
                flags[i] |= PURE;
                ready.push(local);
            }
            for dep in deps {
                uses[dep.index()].push(local);
            }
        }
        while let Some(local) = ready.pop() {
            for &user in &uses[local.index()] {
                let i = user.index();
                pending[i] -= 1;
                if pending[i] == 0 {
                    flags[i] |= PURE;
                    ready.push(user);
                }
            }
        }
        let flags: Rc<[_]> = flags.into();
        self.promotion_flags.insert(key, flags.clone());
        flags
    }

    fn local_origin(&mut self, local: crate::Local, mutable: bool) -> LocalOrigin {
        let frame = self.local_borrows.last_mut().unwrap();
        frame.resize(frame.len().max(local.index() + 1), None);
        *frame[local.index()].get_or_insert_with(|| {
            let origin = LocalOrigin {
                token: self.next_borrow,
                mutable,
            };
            self.next_borrow += 1;
            origin
        })
    }

    fn projected_value(
        &mut self,
        locals: &[Option<Value>],
        value: &Value,
        projection: &[ProjectionElem],
        root: Ty,
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let indexed = matches!(
            projection.last(),
            Some(ProjectionElem::Index(_) | ProjectionElem::ConstantIndex { .. })
        );
        let runtime = self.is_runtime();
        if (runtime || indexed)
            && let Some(deref) = projection
                .iter()
                .rposition(|elem| *elem == ProjectionElem::Deref)
            && deref + 1 < projection.len()
        {
            let root = root.subst(generics);
            let prefix = &projection[..deref];
            let source = self.projection_type(root, prefix);
            if let TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee) = source.kind()
                && (runtime && matches!(source.kind(), TyKind::RawPtr(..))
                    || indexed
                        && deref + 2 == projection.len()
                        && pointee.sequence_elem().is_some()
                        && matches!(source.kind(), TyKind::Ref(..)))
            {
                // Load the projected element without decoding the rest of its allocation.
                let pointer = self.projected_value(locals, value, prefix, root, &[], range)?;
                if (matches!(source.kind(), TyKind::RawPtr(..)) || Self::is_frame_pointer(&pointer))
                    && let (base, _, offset) =
                        self.pointer_origin(pointer.clone(), source, range)?
                    && !matches!(base, Value::RawAddr(_))
                {
                    let align = self.view_layout(pointee, range)?.align;
                    let target = self.projection_type(root, projection);
                    let target = Ty::raw_ptr(flux_ty::Mutability::Not, target);
                    let address = self.projected_address(
                        pointer,
                        source,
                        &projection[deref + 1..],
                        locals,
                        target,
                        range,
                    )?;
                    return self.pointer_value_at(
                        &address,
                        target,
                        target,
                        Some((align, offset)),
                        range,
                    );
                }
            }
        }
        if self.is_runtime()
            && matches!(value, Value::RawAddr(_))
            && projection.first() == Some(&ProjectionElem::Deref)
        {
            let root = root.subst(generics);
            let value = self.pointer_value(value, root, root, range)?;
            let pointee = self.projection_type(root, &projection[..1]);
            return self.projected_value(locals, &value, &projection[1..], pointee, &[], range);
        }
        if self.is_runtime()
            && projection.contains(&ProjectionElem::BoxDeref)
            && let Some(deref) = projection
                .iter()
                .rposition(|elem| matches!(elem, ProjectionElem::Deref | ProjectionElem::BoxDeref))
        {
            let root = root.subst(generics);
            let prefix = &projection[..deref];
            let source = self.projection_type(root, prefix);
            let pointer = self.projected_value(locals, value, prefix, root, &[], range)?;
            let (pointer, source) = self.runtime_place_pointer(pointer, source, range)?;
            let alignment = if deref + 1 < projection.len() {
                let pointee = pointer_pointee(source).ok_or_else(|| unsupported_view(range))?;
                let align = self.view_layout(pointee, range)?.align;
                let (_, _, offset) = self.pointer_origin(pointer.clone(), source, range)?;
                Some((align, offset))
            } else {
                None
            };
            let target = self.projection_type(root, projection);
            let target = Ty::raw_ptr(flux_ty::Mutability::Not, target);
            let pointer = self.projected_address(
                pointer,
                source,
                &projection[deref + 1..],
                locals,
                target,
                range,
            )?;
            return self.pointer_value_at(&pointer, target, target, alignment, range);
        }
        if let Value::Memory { ty, .. } = value {
            let ty = *ty;
            if projection.is_empty() && self.maybe_uninit_array(ty) {
                return Ok(value.clone());
            }
            let first_deref = projection
                .iter()
                .position(|p| *p == ProjectionElem::Deref)
                .unwrap_or(projection.len());
            let prefix = &projection[..first_deref];
            let target_ty = self.projection_type(ty, prefix);
            let mutable = flux_ty::Mutability::Not;
            let source = Ty::raw_ptr(mutable, ty);
            let target = Ty::raw_ptr(mutable, target_ty);
            let address = self.projected_address(
                Value::Ref(Arc::new(value.clone())),
                source,
                prefix,
                locals,
                target,
                range,
            )?;
            let value = if self.is_runtime()
                && let Value::PointerOffset { offset, len, .. } = address
            {
                // Loading a field by value uses the aggregate's alignment.
                self.memory_view(value, ty, offset, target_ty, len, range, 0)?
            } else {
                self.pointer_value(&address, target, target, range)?
            };
            if first_deref == projection.len() {
                return Ok(value);
            }
            return self.projected_value(
                locals,
                &value,
                &projection[first_deref..],
                target_ty,
                &[],
                range,
            );
        }
        let mut reader = |value: &Value, read, range| match read {
            ProjectionRead::Pointer(source, target) => match value {
                Value::Uninit(ty) => self.expand_storage(*ty, range),
                Value::ByteFill { ty, byte } => self.expand_byte_fill(*ty, *byte, range),
                _ => self.pointer_value(value, source, target, range),
            },
            ProjectionRead::UnionField { field, remaining } => {
                let prefix = &projection[..projection.len() - remaining];
                let ty = self.projection_type(root.subst(generics), prefix);
                self.read_union_field(value, ty, field, range)
            }
        };
        let value = project_with_reader(
            locals,
            value,
            projection,
            range,
            &mut BorrowOrigin::default(),
            &mut reader,
        )?;
        self.read_marker(value, range)
    }

    fn projection_type(&self, root: Ty, prefix: &[ProjectionElem]) -> Ty {
        let mut place = crate::PlaceTy::from(root);
        for &elem in prefix {
            place.ty = flux_solve::traits::normalize(self.items, self.sigs, &[], place.ty);
            place = place.project(elem, self.sigs);
        }
        flux_solve::traits::normalize(self.items, self.sigs, &[], place.ty)
    }

    fn read_union_field(
        &mut self,
        value: &Value,
        union: Ty,
        field: u32,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let fields = flux_solve::fields(self.sigs, union).ok_or_else(|| unsupported_view(range))?;
        let target = *fields
            .get(field as usize)
            .ok_or_else(|| unsupported_view(range))?;
        if matches!(value, Value::UnionBytes(_) | Value::Memory { .. }) {
            return self.memory_value(value, union, 0, target, range, 0);
        }
        let Value::Union {
            field: active,
            value,
        } = value
        else {
            return Err(unsupported_view(range));
        };
        let source = *fields
            .get(*active as usize)
            .ok_or_else(|| unsupported_view(range))?;
        if self.view_layout(source, range)?.size < self.view_layout(target, range)?.size {
            return Err(error(
                range,
                "read of uninitialized bytes in union field".into(),
            ));
        }
        self.memory_value(value, source, 0, target, range, 0)
    }

    fn static_value_at(
        &mut self,
        id: ConstId,
        path: &[StaticProjection],
        range: TextRange,
    ) -> Result<(Value, Ty), EvalError> {
        let base = self.sigs.consts[id];
        let ty = static_path_type(self.items, self.sigs, base, path)
            .ok_or_else(|| unsupported_view(range))?;
        self.check_static_address(id, path, ty, range)?;
        let value = self.static_value(id, range)?;
        let projected = if matches!(value, Value::Memory { .. }) {
            let (offset, _) = self.static_path_layout(id, path, range)?;
            self.memory_value(&value, base, offset, ty, range, 0)?
        } else {
            project_static_value(self, base, value, path, range)?
        };
        Ok((projected, ty))
    }

    /// Slice an existing constant reference while retaining static allocation
    /// identity and transient frame provenance.
    fn subslice_value(
        &mut self,
        value: Value,
        start: usize,
        end: usize,
        source_ty: Ty,
        mutable: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let static_origin = match &value {
            Value::Static(id) => Some((*id, Vec::new())),
            Value::StaticPart { id, path } => Some((*id, path.to_vec())),
            _ => None,
        };
        if let Some((id, mut path)) = static_origin {
            let len = static_path_type(self.items, self.sigs, self.sigs.consts[id], &path)
                .and_then(Ty::array_len)
                .ok_or_else(|| error(range, "static slice metadata is not supported yet".into()))?
                as usize;
            if start > end || end > len {
                return Err(error(range, "constant subslice is out of bounds".into()));
            }
            if mutable {
                return Err(error(
                    range,
                    "mutable references in constants are not supported yet".into(),
                ));
            }
            path.push(StaticProjection::Subslice {
                from: start as u64,
                len: (end - start) as u64,
            });
            return Ok(Value::StaticPart {
                id,
                path: path.into(),
            });
        }
        let pointee = pointer_pointee(source_ty).ok_or_else(|| unsupported_view(range))?;
        let element = pointee
            .sequence_elem()
            .or_else(|| (pointee == Ty::STR).then_some(Ty::int(IntTy::U8)))
            .ok_or_else(|| unsupported_view(range))?;
        let count = self.slice_pointer_len(&value, source_ty, range)?;
        if start > end || end as u64 > count {
            return Err(error(range, "constant subslice is out of bounds".into()));
        }
        let (pointer, source, offset) = self.pointer_origin(value, source_ty, range)?;
        let size = self.view_layout(element, range)?.size;
        let delta = (start as u64)
            .checked_mul(size)
            .ok_or_else(|| unsupported_view(range))?;
        let offset = offset
            .checked_add(delta)
            .ok_or_else(|| unsupported_view(range))?;
        if mutable && start != end && (!self.is_runtime() || size != 0) {
            let bytes = ((end - start) as u64)
                .checked_mul(size)
                .ok_or_else(|| unsupported_view(range))?;
            if Self::frame_write_origin(&pointer, offset, bytes).is_none() {
                return Err(error(
                    range,
                    "mutable references in constants are not supported yet".into(),
                ));
            }
        }
        let target = Ty::new(TyKind::Ref(
            if mutable {
                flux_ty::Mutability::Mut
            } else {
                flux_ty::Mutability::Not
            },
            if pointee == Ty::STR {
                Ty::STR
            } else {
                Ty::new(TyKind::Slice(element))
            },
        ));
        Ok(Value::PointerOffset {
            pointer: Arc::new(pointer),
            source,
            offset,
            target,
            len: Some((end - start) as u64),
        })
    }

    /// Attach length metadata to a raw pointer. Check allocation bounds and
    /// reference validity only when actually constructing a reference.
    fn slice_from_pointer(
        &mut self,
        mut value: Value,
        pointer_ty: Ty,
        len: u64,
        result_ty: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if matches!(result_ty.kind(), TyKind::RawPtr(..)) {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            return Ok(Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: result_ty,
                len: Some(len),
            });
        }
        let element = pointer_pointee(result_ty)
            .and_then(Ty::sequence_elem)
            .ok_or_else(|| unsupported_view(range))?;
        let mutable = matches!(result_ty.kind(), TyKind::Ref(flux_ty::Mutability::Mut, _));
        if let Value::RawAddr(address) = value
            && (len == 0
                || self.is_runtime() && {
                    let layout = self.view_layout(element, range)?;
                    layout.size == 0 && !layout.uninhabited
                })
        {
            if matches!(result_ty.kind(), TyKind::Ref(..))
                && (address == 0 || address % self.view_layout(element, range)?.align != 0)
            {
                return Err(error(
                    range,
                    "empty constant slice requires a non-null aligned address".into(),
                ));
            }
            return Ok(Value::PointerOffset {
                pointer: Arc::new(value),
                source: pointer_ty,
                offset: 0,
                target: result_ty,
                len: Some(len),
            });
        }
        let mut stored = pointer_pointee(pointer_ty);
        while let Value::PointerView {
            pointer, source, ..
        } = value
        {
            stored = pointer_pointee(source);
            value = (*pointer).clone();
        }
        if matches!(value, Value::PointerOffset { .. }) {
            let (pointer, source, offset) = self.pointer_origin(value, pointer_ty, range)?;
            if self.is_runtime()
                && let Value::RawAddr(address) = pointer
            {
                return self.slice_from_pointer(
                    Value::RawAddr(address.wrapping_add(offset)),
                    pointer_ty,
                    len,
                    result_ty,
                    range,
                );
            }
            let storage = self.allocation_type(&pointer, source, range)?;
            let size = self.view_layout(storage, range)?.size;
            let bytes = len
                .checked_mul(self.view_layout(element, range)?.size)
                .filter(|&n| n <= i64::MAX as u64)
                .ok_or_else(|| error(range, "constant raw slice size overflows isize".into()))?;
            if offset.checked_add(bytes).is_none_or(|end| end > size) {
                return Err(error(range, "constant raw slice is out of bounds".into()));
            }
            if mutable
                && len != 0
                && (!self.is_runtime() || bytes != 0)
                && Self::frame_write_origin(&pointer, offset, bytes).is_none()
            {
                return Err(error(
                    range,
                    "constant mutable slices require writable local storage".into(),
                ));
            }
            let view = Value::PointerOffset {
                pointer: Arc::new(pointer),
                source,
                offset,
                target: result_ty,
                len: Some(len),
            };
            if matches!(result_ty.kind(), TyKind::Ref(..)) {
                self.validate_reference(&view, result_ty, result_ty, range)?;
            }
            return Ok(view);
        }
        stored = match &value {
            Value::Static(id) => Some(self.sigs.consts[*id]),
            Value::StaticPart { id, path } => {
                static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
            }
            _ => stored,
        };
        let (stored_element, count) = match stored.map(Ty::kind) {
            Some(TyKind::Array(element, count)) => (element, count.as_usize()),
            Some(TyKind::Slice(element)) => {
                let count = match &value {
                    Value::Ref(inner) | Value::InteriorRef(inner) => inner.array_len(),
                    _ => None,
                };
                (element, count)
            }
            _ => {
                return Err(error(
                    range,
                    "constant raw slices require a typed array allocation".into(),
                ));
            }
        };
        if stored_element != element {
            let source = Ty::raw_ptr(
                flux_ty::Mutability::Not,
                stored.ok_or_else(|| unsupported_view(range))?,
            );
            let view = Value::PointerOffset {
                pointer: Arc::new(value),
                source,
                offset: 0,
                target: pointer_ty,
                len: None,
            };
            return self.slice_from_pointer(view, pointer_ty, len, result_ty, range);
        }
        let Some(count) = count else {
            return Err(unsupported_view(range));
        };
        if len > count {
            return Err(error(range, "constant raw slice is out of bounds".into()));
        }
        // No reference is formed by raw-slice construction. Mutable references
        // still obey subslice_value's existing constant-memory restrictions.
        let source_ty = Ty::raw_ptr(
            flux_ty::Mutability::Not,
            stored.ok_or_else(|| unsupported_view(range))?,
        );
        let mut view = self.subslice_value(value, 0, len as usize, source_ty, mutable, range)?;
        if let Value::PointerOffset { target, .. } = &mut view {
            *target = result_ty;
        }
        Ok(view)
    }

    /// The initial value of static `id`, read at `range`. A constant may
    /// not read a `static mut`, whose value may change; a static's
    /// initializer reads its initial value.
    fn static_value(&mut self, id: ConstId, range: TextRange) -> Result<Value, EvalError> {
        let id = self.runtime_linked_static(id);
        let in_static = self
            .in_progress
            .first()
            .is_some_and(|c| self.items.consts[c.konst].is_static.is_some());
        if !self.is_runtime()
            && !in_static
            && (self.items.consts[id].is_static_mut()
                || flux_solve::traits::has_interior_mutability(
                    self.items,
                    self.sigs,
                    self.sigs.consts[id],
                ))
        {
            return Err(error(
                range,
                "constant accesses mutable global memory".to_owned(),
            ));
        }
        if let Some(value) = self.static_memory.get(&id) {
            return Ok(value.clone());
        }
        let outermost = self.in_progress.len() == 1;
        let value = self.eval_const(id).map_err(|e| used(e, range, outermost))?;
        let value = self.byte_storage(value, self.sigs.consts[id], range)?;
        self.static_memory.insert(id, value.clone());
        Ok(value)
    }

    /// Why writing to a static at compile time fails, as rustc says.
    fn static_write(&self) -> &'static str {
        let in_static = self
            .in_progress
            .first()
            .is_some_and(|c| self.items.consts[c.konst].is_static.is_some());
        if in_static {
            "modifying a static's initial value from another static's initializer"
        } else {
            "constant accesses mutable global memory"
        }
    }

    /// The discriminant of variant `variant` of enum `strukt`, as bits:
    /// a literal's, or its constant's value plus the variants since.
    pub fn discriminant(
        &mut self,
        strukt: flux_hir::StructId,
        variant: u32,
    ) -> Result<u128, EvalError> {
        let int = flux_ty::discriminant_ty(self.items, strukt);
        let variants = self.items.structs[strukt]
            .variants
            .as_ref()
            .expect("an enum");
        match variants[variant as usize].discriminant {
            flux_hir::Discriminant::Value(value) => Ok(truncate(value as u128, int)),
            flux_hir::Discriminant::Const { konst, offset } => match self.eval_const(konst)? {
                Value::Int { bits, .. } => Ok(truncate(bits.wrapping_add(u128::from(offset)), int)),
                _ => unreachable!("discriminants are integers"),
            },
        }
    }

    fn is_type_intrinsic(&self, func: FunctionId) -> bool {
        let data = &self.items.functions[func];
        matches!(
            data.intrinsic,
            Some(
                flux_hir::Intrinsic::SizeOf
                    | flux_hir::Intrinsic::AlignOf
                    | flux_hir::Intrinsic::NeedsDrop
                    | flux_hir::Intrinsic::DiscriminantIsSigned
                    | flux_hir::Intrinsic::TypeId
            )
        )
    }

    /// `size_of::<T>()`, `align_of::<T>()` or `needs_drop::<T>()` into
    /// `dest`, then `target`: out of line, so that the frames of
    /// recursive evaluation stay small.
    #[inline(never)]
    fn type_intrinsic(
        &mut self,
        (func, generic_args, generics): (FunctionId, GenericArgs, GenericArgs),
        body: &Body,
        locals: &mut [Option<Value>],
        dest: &Place,
        target: Option<crate::BasicBlock>,
        range: TextRange,
    ) -> Result<crate::BasicBlock, EvalError> {
        let name = self.items.functions[func].name;
        let ty = subst_list(generic_args, generics)
            .first()
            .copied()
            .unwrap_or(Ty::ERROR);
        if !matches!(name.as_str(), "discriminant_is_signed" | "type_id") {
            self.check_field_layout_dependency(ty, range)?;
        }
        let value = if name.as_str() == "type_id" {
            Value::Int {
                bits: flux_solve::type_identity::of(self.items, self.sigs, ty)
                    .map_err(|message| error(range, message.into()))?,
                ty: IntTy::U128,
            }
        } else if name.as_str() == "discriminant_is_signed" {
            Value::Bool(
                self.sigs
                    .discriminant_ty(flux_solve::traits::normalize(
                        self.items,
                        self.sigs,
                        &[],
                        ty,
                    ))
                    .is_some_and(IntTy::is_signed),
            )
        } else if name.as_str() == "needs_drop" {
            Value::Bool(flux_solve::traits::needs_drop(
                self.items,
                self.sigs,
                &[],
                ty,
            ))
        } else {
            let layout = self.layout_of(ty, range)?;
            if !layout.exact {
                return Err(error(
                    range,
                    format!("`{name}` of `{ty}` is not supported yet"),
                ));
            }
            let value = if name.as_str() == "size_of" {
                if layout.size >= crate::layout::TOO_BIG {
                    return Err(error(range, crate::layout::too_big(ty)));
                }
                layout.size
            } else {
                layout.align
            };
            Value::Int {
                bits: u128::from(value),
                ty: IntTy::Usize,
            }
        };
        self.frame_assign(body, locals, generics, dest, value, range)?;
        target.ok_or_else(|| error(range, "entering unreachable code".to_owned()))
    }

    /// Check queries against ADT fields whose array lengths are being evaluated.
    fn check_field_layout_dependency(&self, ty: Ty, range: TextRange) -> Result<(), EvalError> {
        for instance in &self.in_progress {
            if let Some(owner) = self.items.consts[instance.konst]
                .anon
                .and_then(|a| a.self_adt)
            {
                match flux_ty::const_dependencies::stores_adt(self.items, self.sigs, ty, owner) {
                    Ok(false) => {}
                    Ok(true) => return Err(error(
                        range,
                        "cycle detected when evaluating an ADT field constant's layout dependency"
                            .into(),
                    )),
                    Err(message) => return Err(error(range, message.into())),
                }
            }
        }
        Ok(())
    }

    /// The layout of `ty`, with the discriminants of the enums it holds evaluated.
    fn layout_of(&mut self, ty: Ty, range: TextRange) -> Result<crate::layout::Layout, EvalError> {
        let known = self.layout_discriminants(ty, range)?;
        let layouts = crate::layout::Layouts::new(self.items, self.sigs, &known);
        Ok((*layouts.of(ty)).clone())
    }

    fn layout_discriminants(
        &mut self,
        ty: Ty,
        range: TextRange,
    ) -> Result<crate::Discriminants, EvalError> {
        self.check_field_layout_dependency(ty, range)?;
        let mut enums = Vec::new();
        let mut stack = vec![ty];
        let mut seen = FxHashSet::default();
        while let Some(ty) = stack.pop() {
            if !seen.insert(ty) {
                continue;
            }
            match ty.kind() {
                flux_ty::TyKind::Array(elem, _) => stack.push(elem),
                flux_ty::TyKind::Adt(adt, _) => {
                    if self.items.structs[adt.strukt].has_const_discriminants() {
                        enums.push(adt.strukt);
                    }
                    stack.extend(flux_solve::contents(self.sigs, ty).unwrap_or_default());
                }
                _ => stack.extend(flux_solve::contents(self.sigs, ty).unwrap_or_default()),
            }
        }
        let mut known = crate::Discriminants::new();
        for strukt in enums {
            self.layout(strukt, range)?;
            if let Ok(values) = self.discriminants(strukt) {
                known.insert(strukt, values);
            }
        }
        Ok(known)
    }

    fn pointee_layout(
        &mut self,
        pointer: &Value,
        pointer_ty: Ty,
        range: TextRange,
    ) -> Result<(u64, u64), EvalError> {
        let mut ty = pointer_pointee(pointer_ty).ok_or_else(|| unsupported_view(range))?;
        match self.sigs.metadata(ty) {
            flux_ty::Metadata::Length => {
                let len = self.slice_pointer_len(pointer, pointer_ty, range)?;
                let known = self.layout_discriminants(ty, range)?;
                let layouts = crate::layout::Layouts::new(self.items, self.sigs, &known);
                let tail = self.sigs.structural_tail(ty);
                if !layouts.of(ty).exact
                    || matches!(tail.kind(), TyKind::Slice(element) if !layouts.of(element).exact)
                {
                    return Err(unsupported_view(range));
                }
                let (prefix, stride, align) = layouts
                    .length_layout(ty)
                    .ok_or_else(|| unsupported_view(range))?;
                let size = len
                    .checked_mul(stride)
                    .and_then(|bytes| prefix.checked_add(bytes))
                    .and_then(|bytes| bytes.checked_add(align - 1))
                    .map(|bytes| bytes & !(align - 1))
                    .filter(|&bytes| bytes <= i64::MAX as u64)
                    .ok_or_else(|| error(range, "constant dynamic size overflows isize".into()))?;
                return Ok((size, align));
            }
            flux_ty::Metadata::VTable if ty.is_dyn() => {
                let mut pointer = pointer;
                while let Value::PointerView { pointer: inner, .. } = pointer {
                    pointer = inner;
                }
                let Value::DynPointer { concrete, .. } = pointer else {
                    return Err(unsupported_view(range));
                };
                ty = *concrete;
            }
            flux_ty::Metadata::Thin => {}
            _ => return Err(unsupported_view(range)),
        }
        let layout = self.view_layout(ty, range)?;
        if !layout.exact {
            return Err(unsupported_view(range));
        }
        Ok((layout.size, layout.align))
    }

    /// Every discriminant of enum `strukt`, as bits, evaluated: what
    /// making a value of it or matching on it needs.
    pub fn discriminants(&mut self, strukt: flux_hir::StructId) -> Result<Box<[u128]>, EvalError> {
        if let Some(result) = self.discriminants.get(&strukt) {
            return result.clone();
        }
        if let Some(values) = self
            .imported_discriminants
            .and_then(|table| table.get(strukt))
        {
            return Ok(values.clone());
        }
        let count = self.items.structs[strukt].variant_count() as u32;
        let result: Result<Box<[u128]>, EvalError> =
            (0..count).map(|v| self.discriminant(strukt, v)).collect();
        self.discriminants.insert(strukt, result.clone());
        result
    }

    /// The discriminants of enum `strukt`, needed at `range`; another
    /// constant's errors are its own.
    fn layout(&mut self, strukt: flux_hir::StructId, range: TextRange) -> Result<(), EvalError> {
        if !self.items.structs[strukt].has_const_discriminants() {
            return Ok(());
        }
        self.discriminants(strukt)
            .map(drop)
            .map_err(|e| used(e, range, false))
    }

    /// The discriminants of the enums `body` matches on, which rustc
    /// needs to build it.
    fn switched(&mut self, body: &Body) -> Result<(), EvalError> {
        for data in body.blocks.values() {
            if let TerminatorKind::SwitchInt {
                variants: Some(strukt),
                ..
            } = data.terminator.kind
            {
                self.layout(strukt, data.terminator.range)?;
            }
        }
        Ok(())
    }

    /// Runs `body`, of an item with generic arguments `generics`;
    /// `checked` if overflow there is an error.
    fn run(
        &mut self,
        body: &'a Body,
        mut args: Vec<Value>,
        generics: GenericArgs,
        depth: u32,
        checked: bool,
        caller_location: Option<(FileId, u32)>,
    ) -> Result<Value, EvalError> {
        let frame = 0u8;
        let address = &raw const frame as usize;
        if self.promoted.is_empty() {
            self.stack_base = address;
        }
        if self.stack_base.abs_diff(address) > STACK_BUDGET.get() {
            return Err(error(
                body.blocks[Body::entry()].terminator.range,
                "reached the configured maximum number of stack frames".to_owned(),
            ));
        }
        self.promoted.push(&body.promoted);
        self.inline_constants.push(&body.inline_constants);
        let mut locals = self.frames.pop().unwrap_or_default();
        locals.resize(body.locals.len(), None);
        for (param, value) in body.params().zip(args.drain(..)) {
            locals[param.index()] = Some(value);
        }
        self.arguments.push(args);
        self.local_borrows
            .push(self.borrow_frames.pop().unwrap_or_default());
        self.frame_slots.push(Vec::new());
        let result = self.run_body(body, &mut locals, generics, depth, checked, caller_location);
        if self.is_runtime()
            && let Err(error) = &result
        {
            self.runtime_failure(body, error);
        }
        self.frame_slots.pop();
        self.promoted.pop();
        self.inline_constants.pop();
        let mut borrows = self.local_borrows.pop().unwrap();
        for origin in borrows.drain(..).flatten() {
            self.frame_memory.remove(&origin.token);
        }
        self.borrow_frames.push(borrows);
        // No evaluated values survive in scratch storage: in particular, a
        // cached constant must not acquire an extra owner from a dead frame.
        locals.clear();
        self.frames.push(locals);
        result
    }

    fn run_body(
        &mut self,
        body: &Body,
        locals: &mut [Option<Value>],
        generics: GenericArgs,
        depth: u32,
        checked: bool,
        caller_location: Option<(FileId, u32)>,
    ) -> Result<Value, EvalError> {
        let mut block = Body::entry();
        loop {
            let data = &body.blocks[block];
            for statement in &data.statements {
                self.sync_frame(locals);
                self.steps += 1;
                if self.steps > STEP_LIMIT && !self.is_runtime() {
                    return Err(error(
                        statement.range,
                        "constant evaluation is taking a long time".to_owned(),
                    ));
                }
                if let StatementKind::StorageDead(local) = statement.kind
                    && let Some(origin) = self
                        .local_borrows
                        .last_mut()
                        .and_then(|frame| frame.get_mut(local.index()))
                        .and_then(Option::take)
                {
                    self.frame_memory.remove(&origin.token);
                    self.frame_slots
                        .last_mut()
                        .unwrap()
                        .retain(|&(_, token)| token != origin.token);
                }
                if let StatementKind::Assign(dest, rvalue) = &statement.kind {
                    if let Some(Some(Value::Static(_))) = locals.get(dest.local.index())
                        && !dest.projection.is_empty()
                        && !self.is_runtime()
                    {
                        return Err(error(statement.range, self.static_write().to_owned()));
                    }
                    let value =
                        self.rvalue(body, locals, generics, rvalue, statement.range, !checked)?;
                    self.frame_assign(body, locals, generics, dest, value, statement.range)?;
                }
            }
            self.sync_frame(locals);
            let range = data.terminator.range;
            block = match &data.terminator.kind {
                // What a constant drops runs no code: anything else is
                // E0493, reported before evaluation.
                TerminatorKind::Goto(target) | TerminatorKind::Drop { target, .. } => *target,
                TerminatorKind::SwitchInt {
                    discr,
                    targets,
                    otherwise,
                    variants,
                } => {
                    let value = match self.operand(body, locals, generics, discr, range)? {
                        Value::Int { bits, .. } => bits,
                        Value::Bool(b) => u128::from(b),
                        Value::Uninit(_) => {
                            return Err(error(range, "use of an uninitialized value".into()));
                        }
                        Value::Float { .. }
                        | Value::ByteFill { .. }
                        | Value::Function(_)
                        | Value::DynPointer { .. }
                        | Value::Aggregate(_)
                        | Value::Variant { .. }
                        | Value::Union { .. }
                        | Value::UnionBytes(_)
                        | Value::Memory { .. }
                        | Value::Static(_)
                        | Value::StaticPart { .. }
                        | Value::RawAddr(_)
                        | Value::Ref(_)
                        | Value::InteriorRef(_)
                        | Value::PointerOffset { .. }
                        | Value::PointerView { .. }
                        | Value::FramePointer { .. } => {
                            unreachable!("switches on scalars")
                        }
                    };
                    let mut found = *otherwise;
                    for &(v, target) in targets {
                        let v = match *variants {
                            Some(strukt) => self
                                .discriminant(strukt, v as u32)
                                .map_err(|e| used(e, range, false))?,
                            None => v,
                        };
                        if v == value {
                            found = target;
                            break;
                        }
                    }
                    found
                }
                TerminatorKind::Call {
                    func,
                    generic_args,
                    args,
                    dest,
                    target,
                } => {
                    if let Some(message) =
                        self.panic_message(*func, args, body, locals, generics, range)?
                    {
                        return Err(error(range, format!("evaluation panicked: {message}")));
                    }
                    // `size_of`, `align_of` and `needs_drop` are known
                    // here too.
                    if matches!(
                        self.items.functions[*func].intrinsic,
                        Some(flux_hir::Intrinsic::Fmaf32 | flux_hir::Intrinsic::Fmaf64)
                    ) {
                        let values: Vec<_> = args
                            .iter()
                            .map(|arg| self.operand(body, locals, generics, arg, range))
                            .collect::<Result<_, _>>()?;
                        let [
                            Value::Float { bits: x, ty },
                            Value::Float { bits: y, .. },
                            Value::Float { bits: z, .. },
                        ] = values.as_slice()
                        else {
                            unreachable!("typed fused float arguments");
                        };
                        let bits = match ty {
                            flux_ty::FloatTy::F32 => u64::from(
                                f32::from_bits(*x as u32)
                                    .mul_add(f32::from_bits(*y as u32), f32::from_bits(*z as u32))
                                    .to_bits(),
                            ),
                            flux_ty::FloatTy::F64 => f64::from_bits(*x)
                                .mul_add(f64::from_bits(*y), f64::from_bits(*z))
                                .to_bits(),
                        };
                        self.frame_assign(
                            body,
                            locals,
                            generics,
                            dest,
                            Value::Float { bits, ty: *ty },
                            range,
                        )?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if let Some(intrinsic) = self.items.functions[*func]
                        .intrinsic
                        .filter(|intrinsic| intrinsic.is_integer_bit_operation())
                    {
                        let Value::Int { bits, ty } =
                            self.operand(body, locals, generics, &args[0], range)?
                        else {
                            unreachable!("typed integer argument");
                        };
                        self.frame_assign(
                            body,
                            locals,
                            generics,
                            dest,
                            integer_bits(intrinsic, bits, ty),
                            range,
                        )?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if let Some(intrinsic) = self.items.functions[*func]
                        .intrinsic
                        .filter(|intrinsic| intrinsic.is_float_unary())
                    {
                        let Value::Float { bits, ty } =
                            self.operand(body, locals, generics, &args[0], range)?
                        else {
                            unreachable!("typed float argument");
                        };
                        self.frame_assign(
                            body,
                            locals,
                            generics,
                            dest,
                            float_unary(intrinsic, bits, ty),
                            range,
                        )?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if self.is_type_intrinsic(*func) {
                        let call = (*func, *generic_args, generics);
                        block = self.type_intrinsic(call, body, locals, dest, *target, range)?;
                        continue;
                    }
                    if let Some(
                        intrinsic @ (flux_hir::Intrinsic::SizeOfVal
                        | flux_hir::Intrinsic::AlignOfVal),
                    ) = self.items.functions[*func].intrinsic
                        && let [pointer] = &args[..]
                    {
                        let pointer_ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            body.operand_ty(pointer, self.sigs).subst(generics),
                        );
                        let pointer = self.operand(body, locals, generics, pointer, range)?;
                        let (size, align) = self.pointee_layout(&pointer, pointer_ty, range)?;
                        let bits = if intrinsic == flux_hir::Intrinsic::SizeOfVal {
                            size
                        } else {
                            align
                        };
                        self.frame_assign(
                            body,
                            locals,
                            generics,
                            dest,
                            Value::Int {
                                bits: u128::from(bits),
                                ty: IntTy::Usize,
                            },
                            range,
                        )?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::DiscriminantValue)
                        && let [Operand::Copy(pointer) | Operand::Move(pointer)] = &args[..]
                    {
                        let ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            subst_list(generic_args, generics)[0],
                        );
                        let bits = if self.sigs.discriminant_ty(ty).is_some() {
                            let Value::Int { bits, ty } = self.rvalue(
                                body,
                                locals,
                                generics,
                                &Rvalue::Discriminant(pointer.deref()),
                                range,
                                false,
                            )?
                            else {
                                unreachable!("enum discriminants are integers");
                            };
                            if ty.is_signed()
                                && ty.bits() < 128
                                && bits & (1u128 << (ty.bits() - 1)) != 0
                            {
                                bits | (!0u128 << ty.bits())
                            } else {
                                bits
                            }
                        } else {
                            0
                        };
                        self.frame_assign(
                            body,
                            locals,
                            generics,
                            dest,
                            Value::Int {
                                bits,
                                ty: IntTy::U128,
                            },
                            range,
                        )?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::UnreachableUnchecked)
                    {
                        return Err(error(range, "entering unreachable code".into()));
                    }
                    if self.items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::BlackBox)
                    {
                        let value = self.operand(body, locals, generics, &args[0], range)?;
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.is_runtime()
                        && let Some(
                            intrinsic @ (flux_hir::Intrinsic::PtrMetadataWord
                            | flux_hir::Intrinsic::PtrWithMetadata),
                        ) = self.items.functions[*func].intrinsic
                    {
                        let first_ty = body.operand_ty(&args[0], self.sigs).subst(generics);
                        let first = self.operand(body, locals, generics, &args[0], range)?;
                        let value = if intrinsic == flux_hir::Intrinsic::PtrMetadataWord {
                            let word = self.runtime_pointer_metadata(&first, first_ty, range)?;
                            Value::Int {
                                bits: u128::from(word),
                                ty: IntTy::Usize,
                            }
                        } else {
                            let metadata = self.operand(body, locals, generics, &args[1], range)?;
                            let result = body.place_ty(dest, self.sigs).subst(generics);
                            self.runtime_pointer_with_metadata(
                                first, first_ty, &metadata, result, range,
                            )?
                        };
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::PtrIsNull)
                    {
                        let pointer = self.operand(body, locals, generics, &args[0], range)?;
                        let null = self.pointer_is_null(&pointer, range).ok_or_else(|| {
                            error(
                                range,
                                "pointer nullness is unknown during const eval".into(),
                            )
                        })?;
                        self.frame_assign(body, locals, generics, dest, Value::Bool(null), range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::PtrOffsetFrom)
                        && let [pointer, origin] = &args[..]
                    {
                        let pointer = self.operand(body, locals, generics, pointer, range)?;
                        let origin = self.operand(body, locals, generics, origin, range)?;
                        let pointee = subst_list(generic_args, generics)[0];
                        let distance = self.pointer_distance(pointer, origin, pointee, range)?;
                        let result = Value::Int {
                            bits: truncate(distance as u128, IntTy::Isize),
                            ty: IntTy::Isize,
                        };
                        self.frame_assign(body, locals, generics, dest, result, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if matches!(
                        self.items.functions[*func].intrinsic,
                        Some(
                            flux_hir::Intrinsic::PtrAdd
                                | flux_hir::Intrinsic::PtrSub
                                | flux_hir::Intrinsic::PtrOffset
                                | flux_hir::Intrinsic::PtrByteAdd
                                | flux_hir::Intrinsic::PtrByteSub
                                | flux_hir::Intrinsic::PtrWrappingByteOffset
                        )
                    ) && let [pointer, count] = &args[..]
                    {
                        let value = self.operand(body, locals, generics, pointer, range)?;
                        let Value::Int { bits, ty } =
                            self.operand(body, locals, generics, count, range)?
                        else {
                            return Err(unsupported_view(range));
                        };
                        let intrinsic = self.items.functions[*func].intrinsic;
                        let wrapping =
                            intrinsic == Some(flux_hir::Intrinsic::PtrWrappingByteOffset);
                        let count = if wrapping || intrinsic == Some(flux_hir::Intrinsic::PtrOffset)
                        {
                            sign_extend(bits, ty)
                        } else if matches!(
                            intrinsic,
                            Some(flux_hir::Intrinsic::PtrSub | flux_hir::Intrinsic::PtrByteSub)
                        ) {
                            -(bits as i128)
                        } else {
                            bits as i128
                        };
                        let pointer_ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            body.operand_ty(pointer, self.sigs).subst(generics),
                        );
                        let value = if wrapping
                            || matches!(
                                intrinsic,
                                Some(
                                    flux_hir::Intrinsic::PtrByteAdd
                                        | flux_hir::Intrinsic::PtrByteSub
                                )
                            ) {
                            self.pointer_byte_offset(value, pointer_ty, count, wrapping, range)?
                        } else {
                            self.pointer_offset(value, pointer_ty, count, range)?
                        };
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if matches!(
                        self.items.functions[*func].intrinsic,
                        Some(
                            flux_hir::Intrinsic::SliceFromRawParts
                                | flux_hir::Intrinsic::SliceFromRawPartsMut
                                | flux_hir::Intrinsic::RawSliceFromParts
                                | flux_hir::Intrinsic::RawSliceFromPartsMut
                        )
                    ) && let [data, len] = &args[..]
                    {
                        let value = self.operand(body, locals, generics, data, range)?;
                        let Value::Int { bits: len, .. } =
                            self.operand(body, locals, generics, len, range)?
                        else {
                            return Err(unsupported_view(range));
                        };
                        let pointer_ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            body.operand_ty(data, self.sigs).subst(generics),
                        );
                        let value = self.slice_from_pointer(
                            value,
                            pointer_ty,
                            len as u64,
                            flux_solve::traits::normalize(
                                self.items,
                                self.sigs,
                                &[],
                                body.place_ty(dest, self.sigs).subst(generics),
                            ),
                            range,
                        )?;
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::RawSliceLen)
                        && let [Operand::Copy(pointer) | Operand::Move(pointer)] = &args[..]
                    {
                        let value = self.rvalue(
                            body,
                            locals,
                            generics,
                            &Rvalue::Len {
                                place: pointer.deref(),
                                borrows: false,
                            },
                            range,
                            false,
                        )?;
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        match target {
                            Some(target) => {
                                block = *target;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if matches!(
                        self.items.functions[*func].intrinsic,
                        Some(flux_hir::Intrinsic::Subslice | flux_hir::Intrinsic::SubsliceMut)
                    ) && let [slice, start, end] = &args[..]
                    {
                        let value = self.operand(body, locals, generics, slice, range)?;
                        let start = self.operand(body, locals, generics, start, range)?;
                        let end = self.operand(body, locals, generics, end, range)?;
                        let (Value::Int { bits: start, .. }, Value::Int { bits: end, .. }) =
                            (start, end)
                        else {
                            return Err(error(
                                range,
                                "constant subslice bounds must be integers".into(),
                            ));
                        };
                        let value = self.subslice_value(
                            value,
                            start as usize,
                            end as usize,
                            flux_solve::traits::normalize(
                                self.items,
                                self.sigs,
                                &[],
                                body.operand_ty(slice, self.sigs).subst(generics),
                            ),
                            self.items.functions[*func].intrinsic
                                == Some(flux_hir::Intrinsic::SubsliceMut),
                            range,
                        )?;
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if self.items.functions[*func].intrinsic == Some(flux_hir::Intrinsic::Transmute)
                    {
                        let from = generic_args[0].subst(generics);
                        let to = generic_args[1].subst(generics);
                        let value = self.operand(body, locals, generics, &args[0], range)?;
                        let value = self.transmute(value, from, to, range)?;
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        match target {
                            Some(target) => {
                                block = *target;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if let Some(
                        intrinsic @ (flux_hir::Intrinsic::Copy
                        | flux_hir::Intrinsic::CopyNonoverlapping),
                    ) = self.items.functions[*func].intrinsic
                    {
                        let source = self.operand(body, locals, generics, &args[0], range)?;
                        let destination = self.operand(body, locals, generics, &args[1], range)?;
                        let Value::Int { bits: count, .. } =
                            self.operand(body, locals, generics, &args[2], range)?
                        else {
                            return Err(unsupported_view(range));
                        };
                        let ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            subst_list(generic_args, generics)[0],
                        );
                        self.release_frame(locals);
                        self.copy_storage(source, destination, ty, count as u64, intrinsic, range)?;
                        self.frame_assign(body, locals, generics, dest, Value::unit(), range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::WriteBytes)
                    {
                        let destination = self.operand(body, locals, generics, &args[0], range)?;
                        let Value::Int { bits: byte, .. } =
                            self.operand(body, locals, generics, &args[1], range)?
                        else {
                            return Err(unsupported_view(range));
                        };
                        let Value::Int { bits: count, .. } =
                            self.operand(body, locals, generics, &args[2], range)?
                        else {
                            return Err(unsupported_view(range));
                        };
                        let ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            subst_list(generic_args, generics)[0],
                        );
                        self.release_frame(locals);
                        self.fill_storage(destination, ty, count as u64, byte as u8, range)?;
                        self.frame_assign(body, locals, generics, dest, Value::unit(), range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if let Some(intrinsic) = self.items.functions[*func].intrinsic
                        && (matches!(
                            intrinsic,
                            flux_hir::Intrinsic::Write
                                | flux_hir::Intrinsic::Read
                                | flux_hir::Intrinsic::ReadUnaligned
                        ) || self.is_runtime()
                            && matches!(
                                intrinsic,
                                flux_hir::Intrinsic::ReadVolatile
                                    | flux_hir::Intrinsic::WriteVolatile
                            ))
                    {
                        let pointer = self.operand(body, locals, generics, &args[0], range)?;
                        let ty = subst_list(generic_args, generics)[0];
                        let value = if matches!(
                            intrinsic,
                            flux_hir::Intrinsic::Write | flux_hir::Intrinsic::WriteVolatile
                        ) {
                            let value = self.operand(body, locals, generics, &args[1], range)?;
                            self.release_frame(locals);
                            self.frame_store(
                                &pointer,
                                Ty::raw_ptr(flux_ty::Mutability::Mut, ty),
                                value,
                                range,
                            )?;
                            Value::unit()
                        } else if intrinsic == flux_hir::Intrinsic::ReadUnaligned {
                            self.read_unaligned(pointer, ty, range)?
                        } else {
                            self.pointer_value(
                                &pointer,
                                Ty::raw_ptr(flux_ty::Mutability::Not, ty),
                                Ty::raw_ptr(flux_ty::Mutability::Not, ty),
                                range,
                            )?
                        };
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    if let Some(
                        intrinsic @ (flux_hir::Intrinsic::Uninit
                        | flux_hir::Intrinsic::ZeroedMaybeUninit),
                    ) = self.items.functions[*func].intrinsic
                    {
                        let ty = flux_solve::traits::normalize(
                            self.items,
                            self.sigs,
                            &[],
                            body.place_ty(dest, self.sigs).subst(generics),
                        );
                        if !self.maybe_uninit(ty) {
                            return Err(error(
                                range,
                                "constant storage intrinsic requires `MaybeUninit`".into(),
                            ));
                        }
                        let value = if intrinsic == flux_hir::Intrinsic::Uninit {
                            Value::Uninit(ty)
                        } else {
                            Value::ByteFill { ty, byte: 0 }
                        };
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        match target {
                            Some(next) => {
                                block = *next;
                                continue;
                            }
                            None => return Err(error(range, "entering unreachable code".into())),
                        }
                    }
                    let call_site = || {
                        caller_location.unwrap_or_else(|| {
                            let file = body
                                .owner
                                .map(|id| self.items.functions[id].loc.file)
                                .or_else(|| {
                                    body.constant_owner.map(|id| self.items.consts[id].loc.file)
                                });
                            let offset =
                                body.fn_spans.get(&block).copied().unwrap_or(range.start());
                            (file.unwrap_or(FileId::UNKNOWN), offset)
                        })
                    };
                    if self.items.functions[*func].intrinsic
                        == Some(flux_hir::Intrinsic::CallerLocation)
                    {
                        let (file, offset) = call_site();
                        let value = Value::Ref(Arc::new(self.location(file, offset)));
                        self.frame_assign(body, locals, generics, dest, value, range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.is_runtime()
                        && self.items.functions[*func].intrinsic
                            == Some(flux_hir::Intrinsic::DropInPlace)
                    {
                        let Value::DynPointer {
                            pointer, concrete, ..
                        } = self.operand(body, locals, generics, &args[0], range)?
                        else {
                            return Err(error(range, "invalid dynamic drop pointer".into()));
                        };
                        if let Some(instance) =
                            crate::vtable::drop_entry(self.items, self.sigs, concrete)
                        {
                            let location = call_site();
                            self.release_frame(locals);
                            self.call(
                                instance,
                                vec![pointer.as_ref().clone()],
                                depth,
                                range,
                                checked,
                                location,
                            )?;
                        }
                        self.frame_assign(body, locals, generics, dest, Value::unit(), range)?;
                        block = target
                            .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                        continue;
                    }
                    if self.is_runtime() {
                        let function = &self.items.functions[*func];
                        let name = function.name.as_str();
                        let runtime_intrinsic = crate::mono::atomic_intrinsic(name).is_some()
                            || matches!(
                                function.intrinsic,
                                Some(flux_hir::Intrinsic::BlackBox | flux_hir::Intrinsic::SpinLoop)
                            );
                        if runtime_intrinsic {
                            let values = args
                                .iter()
                                .map(|arg| self.operand(body, locals, generics, arg, range))
                                .collect::<Result<_, _>>()?;
                            self.release_frame(locals);
                            let args = Ty::list(&subst_list(generic_args, generics));
                            let value = self.foreign(*func, values, args, range)?;
                            self.frame_assign(body, locals, generics, dest, value, range)?;
                            block = target
                                .ok_or_else(|| error(range, "entering unreachable code".into()))?;
                            continue;
                        }
                    }
                    if let Some(intrinsic) = self.items.functions[*func].intrinsic
                        && !(self.is_runtime() && intrinsic.is_coroutine())
                    {
                        if self.is_runtime() {
                            return Err(error(
                                range,
                                format!("intrinsic `{}` is unsupported", intrinsic.name()),
                            ));
                        }
                        return Err(error(
                            range,
                            "this operation is not supported in constants yet".to_owned(),
                        ));
                    }
                    let location = call_site();
                    let mut values = self.arguments.pop().unwrap_or_default();
                    for arg in args {
                        match self.operand(body, locals, generics, arg, range) {
                            Ok(value) => values.push(value),
                            Err(e) => {
                                values.clear();
                                self.arguments.push(values);
                                return Err(e);
                            }
                        }
                    }
                    let callee = flux_ty::Instance {
                        function: *func,
                        args: Ty::list(&subst_list(generic_args, generics)),
                    };
                    self.release_frame(locals);
                    let value = self.call(callee, values, depth, range, checked, location)?;
                    self.frame_assign(body, locals, generics, dest, value, range)?;
                    match target {
                        Some(target) => *target,
                        None => return Err(error(range, "entering unreachable code".to_owned())),
                    }
                }
                TerminatorKind::CallIndirect {
                    callee,
                    args,
                    dest,
                    target,
                } if self.is_runtime() => {
                    let signature = body.operand_ty(callee, self.sigs).subst(generics);
                    let Value::Function(instance) =
                        self.operand(body, locals, generics, callee, range)?
                    else {
                        return Err(error(range, "invalid function pointer".into()));
                    };
                    let mut values: Vec<_> = args
                        .iter()
                        .map(|arg| self.operand(body, locals, generics, arg, range))
                        .collect::<Result<_, _>>()?;
                    if let (TyKind::FnPtr(signature), [receiver, tuple]) =
                        (signature.kind(), instance.args)
                        && let TyKind::Closure(_, closure_args) = receiver.kind()
                        && flux_ty::ClosureArgs::split(closure_args)
                            .upvar_types()
                            .is_empty()
                        && let TyKind::Tuple(fields) = tuple.kind()
                        && signature.params() == fields
                        && matches!(self.items.functions[instance.function].owner,
                            Some(flux_hir::Owner::Trait(trait_))
                            if flux_ty::fn_trait_kind(self.items, trait_) == Some(flux_ty::ClosureKind::FnOnce))
                    {
                        // The native ABI omits the captureless receiver and flattens Rust-call's tuple.
                        values = vec![Value::unit(), Value::Aggregate(values.into())];
                    }
                    let file = body
                        .owner
                        .map_or(FileId::UNKNOWN, |id| self.items.functions[id].loc.file);
                    self.release_frame(locals);
                    let value = self.call(
                        instance,
                        values,
                        depth,
                        range,
                        checked,
                        (file, range.start()),
                    )?;
                    self.frame_assign(body, locals, generics, dest, value, range)?;
                    target.ok_or_else(|| error(range, "entering unreachable code".into()))?
                }
                // Reported by type checking.
                TerminatorKind::CallIndirect { .. } => {
                    return Err(error(
                        range,
                        "function pointer calls are not allowed in constants".to_owned(),
                    ));
                }
                TerminatorKind::Assert {
                    cond,
                    expected,
                    msg,
                    target,
                } => {
                    let Value::Bool(value) = self.operand(body, locals, generics, cond, range)?
                    else {
                        unreachable!("assertions test booleans")
                    };
                    if value != *expected {
                        let message = self.assert_message(body, locals, generics, msg, range)?;
                        return Err(error(range, message));
                    }
                    *target
                }
                TerminatorKind::Return => {
                    let ty = body.locals[Body::RETURN].ty.subst(generics);
                    let mut value = locals[Body::RETURN.index()]
                        .take()
                        .or_else(|| (self.is_runtime() && ty == Ty::UNIT).then(Value::unit))
                        .ok_or_else(|| error(range, "constant has no value".into()))?;
                    self.materialize_storage(&mut value, ty, range)?;
                    self.initialized(&value, ty, range)?;
                    return Ok(value);
                }
                TerminatorKind::UnwindResume
                | TerminatorKind::UnwindTerminate
                | TerminatorKind::Unreachable => {
                    return Err(error(range, "entering unreachable code".to_owned()));
                }
            };
        }
    }

    /// Calls `func`, a `const fn`; errors inside it are reported at the
    /// call.
    fn call(
        &mut self,
        mut instance: flux_ty::Instance,
        mut args: Vec<Value>,
        depth: u32,
        range: TextRange,
        checked: bool,
        location: (FileId, u32),
    ) -> Result<Value, EvalError> {
        if self.is_runtime()
            && let Some(receiver) = args.first_mut()
        {
            instance = self.runtime_virtual_call(instance, receiver, range)?;
        }
        let instance = flux_solve::traits::resolve_instance(self.items, self.sigs, instance);
        let func: FunctionId = instance.function;
        if flux_ty::const_dependencies::queries_pointer_metadata(self.items, func)
            && let Some(&ty) = instance.args.first()
        {
            self.check_field_layout_dependency(ty, range)?;
        }
        let runtime = self.is_runtime();
        if runtime && self.items.functions[func].is_extern {
            return self.foreign(func, args, instance.args, range);
        }
        let callee = if runtime {
            self.runtime_body(instance)
        } else if let Some(body) = self.functions.get(func) {
            Some(body)
        } else if let Some(provider) = self.imported_provider {
            provider
                .function(self.items, self.sigs, func)
                .map_err(|e| error(range, e.to_string()))?
        } else if let Some(mir) = self.mir_provider {
            mir.function_body(self.items, self.sigs, func)
                .map_err(|e| error(range, e.to_string()))?
        } else {
            None
        };
        let Some(callee) = callee else {
            if runtime {
                return Err(error(
                    range,
                    format!("missing mir body for `{}`", self.items.functions[func].name),
                ));
            }
            self.unbuilt_functions.push(func);
            return Err(error(
                range,
                "calling this function in constants is not supported yet".to_owned(),
            ));
        };
        if !self.switched.contains(&func) {
            self.switched(callee).map_err(|e| at_call(e, range))?;
            self.switched.insert(func);
        }
        if depth >= self.depth_limit {
            return Err(error(
                range,
                "reached the configured maximum number of stack frames".to_owned(),
            ));
        }
        // A function's own arithmetic follows `-C overflow-checks`, off in
        // flux, unless it inherits its caller's.
        let checked = checked && callee.inherits_overflow_checks;
        let caller_location = self.items.functions[func].track_caller.then_some(location);
        self.run(
            callee,
            args,
            if runtime { &[] } else { instance.args },
            depth + 1,
            checked,
            caller_location,
        )
        .map_err(|e| at_call(e, range))
    }

    fn location(&self, file: FileId, offset: u32) -> Value {
        let (file, offset) = self.items.source_offset(file, offset);
        let Some(source) = self.items.files.get(&file) else {
            return Value::caller_location("", 1, 1);
        };
        let text = source.text();
        let at = text.floor_char_boundary((offset as usize).min(text.len()));
        let prefix = &text[..at];
        let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
        let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        Value::caller_location(&source.path.to_string_lossy(), line, column)
    }

    fn assert_message(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        msg: &AssertMessage,
        range: TextRange,
    ) -> Result<String, EvalError> {
        let mut show = |op: &Operand| -> Result<String, EvalError> {
            Ok(show(&self.operand(body, locals, generics, op, range)?))
        };
        Ok(match msg {
            AssertMessage::DivisionByZero(l) => format!("attempt to divide `{}` by zero", show(l)?),
            AssertMessage::RemainderByZero(l) => format!(
                "attempt to calculate the remainder of `{}` with a divisor of zero",
                show(l)?
            ),
            AssertMessage::DivisionOverflow(l, r) => {
                format!(
                    "attempt to compute `{} / {}`, which would overflow",
                    show(l)?,
                    show(r)?
                )
            }
            AssertMessage::RemainderOverflow(l, r) => {
                format!(
                    "attempt to compute `{} % {}`, which would overflow",
                    show(l)?,
                    show(r)?
                )
            }
            AssertMessage::BoundsCheck { len, index } => {
                let mut number = |op: &Operand| -> Result<u128, EvalError> {
                    match self.operand(body, locals, generics, op, range)? {
                        Value::Int { bits, .. } => Ok(bits),
                        _ => unreachable!("lengths and indices are integers"),
                    }
                };
                format!(
                    "index out of bounds: the length is {} but the index is {}",
                    number(len)?,
                    number(index)?
                )
            }
        })
    }

    /// The message of a call of one of `core`'s panics, if `func` is
    /// one whose message is known: `panic`'s, a `c"..."` or a `"..."`,
    /// or `panic_display`'s `&str` (`panic!("{}", s)`, `expect`). Out
    /// of line, as evaluation recurses through its caller.
    #[inline(never)]
    fn panic_message(
        &mut self,
        func: FunctionId,
        args: &[Operand],
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Option<String>, EvalError> {
        if Some(func) == self.items.panic_fn {
            let message = match args.first() {
                Some(Operand::Const(Constant::CStr(index))) => {
                    String::from_utf8_lossy(&body.c_strings[*index as usize]).into_owned()
                }
                Some(Operand::Const(Constant::Promoted { index, ty }))
                    if *ty == Ty::new(flux_ty::TyKind::Ref(flux_ty::Mutability::Not, Ty::STR)) =>
                {
                    let bytes: Vec<u8> = match body.promoted.get(*index as usize) {
                        Some(Value::Aggregate(bytes)) => bytes
                            .iter()
                            .map(|b| match b {
                                Value::Int { bits, .. } => *bits as u8,
                                _ => b'?',
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => "explicit panic".to_owned(),
            };
            return Ok(Some(message));
        }
        if self.items.functions[func].do_not_const_check
            && self
                .items
                .lang_fns
                .get(&flux_intern::Symbol::intern("panic_float_clamp"))
                == Some(&func)
        {
            return Ok(Some("min > max, or either was NaN".to_owned()));
        }
        let display = self
            .items
            .lang_fns
            .get(&flux_intern::Symbol::intern("panic_display"));
        if display == Some(&func)
            && let Some(arg) = args.first()
        {
            let value = self.operand(body, locals, generics, arg, range)?;
            return self.panic_string(value, range);
        }
        Ok(None)
    }

    /// Reads the validated elements of a named shared slice pattern.
    pub(crate) fn slice_pattern_elements(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<Option<Arc<[Value]>>, EvalError> {
        let viewed = match value {
            Value::PointerView {
                pointer,
                source,
                target,
            } => self.pointer_value(pointer, *source, *target, range)?,
            _ => self.pointer_value(value, ty, ty, range)?,
        };
        match viewed {
            Value::Aggregate(fields) => Ok(Some(fields)),
            _ => Ok(None),
        }
    }

    /// Validate the actual bytes behind an evaluated shared string pattern.
    /// Pointer views retain their allocation, offset and length checks.
    pub(crate) fn is_string_pattern(
        &mut self,
        value: &Value,
        range: TextRange,
    ) -> Result<bool, EvalError> {
        let ty = Ty::new(TyKind::Ref(flux_ty::Mutability::Not, Ty::STR));
        let bytes = match value {
            Value::PointerView {
                pointer,
                source,
                target,
            } => self.pointer_value(pointer, *source, *target, range)?,
            _ => self.pointer_value(value, ty, ty, range)?,
        };
        Ok(str_value(&Value::Ref(Arc::new(bytes))).is_some())
    }

    /// Formatting a panic reads live transient references just as ordinary
    /// evaluation does. These wrappers cannot be stripped without checking
    /// their frame tokens first.
    fn panic_string(
        &mut self,
        mut value: Value,
        range: TextRange,
    ) -> Result<Option<String>, EvalError> {
        for _ in 0..=DEPTH_LIMIT {
            value = match value {
                Value::PointerOffset { target, .. } => {
                    self.pointer_value(&value, target, target, range)?
                }
                Value::FramePointer { ty, .. } => {
                    let pointer = Ty::raw_ptr(flux_ty::Mutability::Not, ty);
                    self.pointer_value(&value, pointer, pointer, range)?
                }
                Value::PointerView {
                    pointer,
                    source,
                    target,
                } => self.pointer_value(&pointer, source, target, range)?,
                Value::Ref(inner) => (*inner).clone(),
                Value::Aggregate(_) => return Ok(str_value(&Value::Ref(Arc::new(value)))),
                _ => return Ok(None),
            };
        }
        Err(unsupported_view(range))
    }

    fn operand(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        operand: &Operand,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        match operand {
            Operand::Copy(place) | Operand::Move(place) => {
                // Through a static's address: its initial value.
                if let Some(Some(Value::Static(id))) = locals.get(place.local.index())
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                {
                    let value = self.static_value(*id, range)?;
                    return self.projected_value(
                        locals,
                        &value,
                        &place.projection[1..],
                        self.sigs.consts[*id],
                        &[],
                        range,
                    );
                }
                if let Some(Some(Value::StaticPart { id, path })) = locals.get(place.local.index())
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                {
                    let (value, ty) = self.static_value_at(*id, path, range)?;
                    return self.projected_value(
                        locals,
                        &value,
                        &place.projection[1..],
                        ty,
                        &[],
                        range,
                    );
                }
                let value = locals[place.local.index()]
                    .as_ref()
                    .ok_or_else(|| error(range, "use of an uninitialized value".into()))?;
                self.projected_value(
                    locals,
                    value,
                    &place.projection,
                    body.locals[place.local].ty,
                    generics,
                    range,
                )
            }
            Operand::Const(constant) => match *constant {
                Constant::Static { id, .. } => Ok(Value::Static(self.runtime_linked_static(id))),
                Constant::ItemRef { id, args, .. } => {
                    let instance = flux_ty::ConstInstance {
                        konst: id,
                        args: Ty::list(&subst_list(args, generics)),
                    };
                    self.eval_instance(instance)
                        .map(|value| Value::Ref(Arc::new(value)))
                }
                Constant::Inline { index, .. } => {
                    let constant = self
                        .inline_constants
                        .last()
                        .and_then(|entries| entries.get(index as usize))
                        .ok_or_else(|| error(range, "inline constant is missing".into()))?;
                    self.inline_value(constant, generics, range)
                }
                Constant::Promoted { index, .. } => {
                    let value = self
                        .promoted
                        .last()
                        .and_then(|p| p.get(index as usize))
                        .cloned()
                        .ok_or_else(|| error(range, "a promoted constant is missing".to_owned()))?;
                    let value = if generics.is_empty() {
                        value
                    } else {
                        value.map_functions(&|instance| {
                            flux_solve::traits::resolve_instance(
                                self.items,
                                self.sigs,
                                flux_ty::Instance {
                                    function: instance.function,
                                    args: Ty::list(&subst_list(instance.args, generics)),
                                },
                            )
                        })
                    };
                    self.promoted_layouts(&value, range)?;
                    Ok(Value::Ref(Arc::new(value)))
                }
                Constant::Fn { function, args, .. } => {
                    Ok(Value::Function(flux_solve::traits::resolve_instance(
                        self.items,
                        self.sigs,
                        flux_ty::Instance {
                            function,
                            args: Ty::list(&subst_list(args, generics)),
                        },
                    )))
                }
                Constant::Float { bits, ty } => Ok(Value::Float { bits, ty }),
                Constant::Int { bits, ty } => Ok(Value::Int { bits, ty }),
                Constant::Bool(b) => Ok(Value::Bool(b)),
                Constant::Char(c) => Ok(Value::Int {
                    bits: u128::from(c),
                    ty: IntTy::U32,
                }),
                Constant::Unit | Constant::FnItem(_) => Ok(Value::unit()),
                Constant::CStr(index) => {
                    let bytes = body.c_strings[index as usize]
                        .iter()
                        .copied()
                        .chain(std::iter::once(0))
                        .map(|byte| Value::Int {
                            bits: u128::from(byte),
                            ty: IntTy::U8,
                        })
                        .collect();
                    Ok(Value::Ref(Arc::new(Value::Aggregate(bytes))))
                }
                Constant::TyConst { value, ty } => {
                    match Constant::of_ty_const(value.subst(generics), ty) {
                        Constant::TyConst { .. } => Err(error(
                            range,
                            "constant depends on a generic parameter".to_owned(),
                        )),
                        known => {
                            self.operand(body, locals, generics, &Operand::Const(known), range)
                        }
                    }
                }
                Constant::Item { id, args, .. } => {
                    let c = ConstInstance {
                        konst: id,
                        args: Ty::list(&subst_list(args, generics)),
                    };
                    let outermost = self.in_progress.len() == 1;
                    self.eval_instance(c).map_err(|e| used(e, range, outermost))
                }
            },
        }
    }

    /// Promotion bypasses aggregate evaluation. Constructing an enum
    /// still needs all its discriminants, including when nested in an
    /// array, so preserve layout errors and discriminant cycle checks.
    fn promoted_layouts(&mut self, value: &Value, range: TextRange) -> Result<(), EvalError> {
        match value {
            Value::Variant { strukt, fields, .. } => {
                self.layout(*strukt, range)?;
                for field in fields.iter() {
                    self.promoted_layouts(field, range)?;
                }
            }
            Value::Memory { bytes, .. } => {
                for (_, _, value) in bytes.pointers() {
                    self.promoted_layouts(value, range)?;
                }
            }
            Value::Aggregate(fields) => {
                for field in fields.iter() {
                    self.promoted_layouts(field, range)?;
                }
            }
            Value::Ref(value) | Value::Union { value, .. } | Value::InteriorRef(value) => {
                self.promoted_layouts(value, range)?
            }
            Value::PointerView { pointer, .. }
            | Value::PointerOffset { pointer, .. }
            | Value::DynPointer { pointer, .. } => self.promoted_layouts(pointer, range)?,
            Value::Uninit(_)
            | Value::ByteFill { .. }
            | Value::UnionBytes(_)
            | Value::Float { .. }
            | Value::Int { .. }
            | Value::Bool(_)
            | Value::Static(_)
            | Value::StaticPart { .. }
            | Value::RawAddr(_)
            | Value::FramePointer { .. }
            | Value::Function(_) => {}
        }
        Ok(())
    }

    fn rvalue(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        rvalue: &Rvalue,
        range: TextRange,
        wrapping: bool,
    ) -> Result<Value, EvalError> {
        // Constant dependencies usually pass through a plain operand. Keep
        // that recursive path out of the stack-heavy computation frame.
        if let Rvalue::Use(op) = rvalue {
            self.operand(body, locals, generics, op, range)
        } else {
            self.computed_rvalue(body, locals, generics, rvalue, range, wrapping)
        }
    }

    #[inline(never)]
    fn computed_rvalue(
        &mut self,
        body: &Body,
        locals: &[Option<Value>],
        generics: GenericArgs,
        rvalue: &Rvalue,
        range: TextRange,
        wrapping: bool,
    ) -> Result<Value, EvalError> {
        match rvalue {
            Rvalue::WithAddr(ptr, address) if self.is_runtime() => {
                let ty = body.operand_ty(ptr, self.sigs).subst(generics);
                let ptr = self.operand(body, locals, generics, ptr, range)?;
                let Value::Int { bits, .. } =
                    self.operand(body, locals, generics, address, range)?
                else {
                    return Err(error(
                        range,
                        "pointer mapping needs an integer address".into(),
                    ));
                };
                let original = self.runtime_address(ptr.clone(), ty, false, range)?;
                self.pointer_byte_offset(
                    ptr,
                    ty,
                    i128::from(bits as u64) - i128::from(original),
                    true,
                    range,
                )
            }
            Rvalue::WithAddr(..) => Err(error(
                range,
                "pointer address mapping is not supported in constants".into(),
            )),
            Rvalue::OffsetOf(ty, fields) => {
                let mut ty = ty.subst(generics);
                let mut offset = 0u64;
                for &field in fields {
                    ty = flux_solve::traits::normalize(self.items, self.sigs, &[], ty);
                    let layout = self.layout_of(ty, range)?;
                    if !layout.exact {
                        return Err(error(range, "field offset requires a known layout".into()));
                    }
                    let next = flux_solve::fields(self.sigs, ty)
                        .and_then(|f| f.get(field as usize))
                        .copied()
                        .ok_or_else(|| error(range, "invalid field offset path".into()))?;
                    offset += layout.field_offset(0, field);
                    ty = next;
                }
                Ok(Value::Int {
                    bits: offset as u128,
                    ty: IntTy::Usize,
                })
            }
            Rvalue::InlineAsm { .. } => Err(error(
                range,
                "inline assembly is not allowed in constants".into(),
            )),
            Rvalue::Use(_) => unreachable!("plain operands bypass this frame"),
            Rvalue::Aggregate(kind, ops) => {
                if let AggregateKind::Union(_, field) = *kind {
                    let value = self.operand(body, locals, generics, &ops[0], range)?;
                    return Ok(Value::Union {
                        field,
                        value: Arc::new(value),
                    });
                }
                if let AggregateKind::Variant(strukt, _) = *kind {
                    self.layout(strukt, range)?;
                }
                let fields = if ops.is_empty() {
                    Value::empty_fields()
                } else {
                    ops.iter()
                        .map(|op| self.operand(body, locals, generics, op, range))
                        .collect::<Result<Arc<[_]>, _>>()?
                };
                if let AggregateKind::Struct(strukt) = *kind {
                    self.validate_lang_fields(strukt, &fields, range)?;
                }
                Ok(match *kind {
                    AggregateKind::Variant(strukt, index) => Value::Variant {
                        strukt,
                        index,
                        fields,
                    },
                    AggregateKind::Union(..) => unreachable!("handled before collecting fields"),
                    AggregateKind::Tuple
                    | AggregateKind::Struct(_)
                    | AggregateKind::Array(_)
                    | AggregateKind::Closure => Value::Aggregate(fields),
                })
            }
            Rvalue::Repeat(op, count) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let element = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(op, self.sigs).subst(generics),
                );
                let count = count.subst(generics).as_usize().unwrap_or(0);
                let ty = Ty::array(element, count);
                if count >= MIN_FILL
                    && matches!(value, Value::Uninit(_))
                    && self.maybe_uninit(element)
                {
                    return self.byte_storage(Value::Uninit(ty), ty, range);
                }
                value.repeated(ty).ok_or_else(|| {
                    error(
                        range,
                        "arrays this large in constants are not supported yet".to_owned(),
                    )
                })
            }
            // An array's length is its type's; a slice is behind a
            // reference.
            Rvalue::Len { place, .. } => {
                let ty = body.place_ty(place, self.sigs).subst(generics);
                // Slice metadata is known from the stored array path. Reading
                // its length must not read an interior-mutable allocation.
                let stored = if place.projection.as_ref() == [ProjectionElem::Deref] {
                    let mut pointer = locals.get(place.local.index()).and_then(Option::as_ref);
                    while let Some(Value::PointerView { pointer: inner, .. }) = pointer {
                        pointer = Some(inner.as_ref());
                    }
                    if let Some(Value::PointerOffset { len: Some(len), .. }) = pointer {
                        return Ok(Value::Int {
                            bits: u128::from(*len),
                            ty: IntTy::Usize,
                        });
                    }
                    match pointer {
                        Some(pointer @ Value::FramePointer { .. }) => {
                            // A slice's length belongs to its pointer metadata,
                            // not to the mutable elements. The allocation shape
                            // is fixed for this borrow; checking its frame token
                            // does not require reading its copied contents.
                            Some(self.allocation_type(
                                pointer,
                                body.locals[place.local].ty.subst(generics),
                                range,
                            )?)
                        }
                        Some(Value::Static(id)) => Some(self.sigs.consts[*id]),
                        Some(Value::StaticPart { id, path }) => {
                            static_path_type(self.items, self.sigs, self.sigs.consts[*id], path)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(len) = ty.array_len().or_else(|| stored.and_then(Ty::array_len)) {
                    Ok(Value::Int {
                        bits: u128::from(len),
                        ty: IntTy::Usize,
                    })
                } else {
                    match self.operand(
                        body,
                        locals,
                        generics,
                        &Operand::Copy(place.clone()),
                        range,
                    )? {
                        value if let Some(len) = value.array_len() => Ok(Value::Int {
                            bits: u128::from(len),
                            ty: IntTy::Usize,
                        }),
                        _ => Err(error(
                            range,
                            "references in constants are not supported yet".into(),
                        )),
                    }
                }
            }
            Rvalue::Discriminant(place) | Rvalue::DiscriminantForDrop(place) => {
                match self.operand(body, locals, generics, &Operand::Copy(place.clone()), range)? {
                    Value::Variant { strukt, index, .. } => {
                        let bits = self
                            .discriminant(strukt, index)
                            .map_err(|e| used(e, range, false))?;
                        Ok(Value::Int {
                            bits,
                            ty: flux_ty::discriminant_ty(self.items, strukt),
                        })
                    }
                    _ => unreachable!("discriminants are of enums"),
                }
            }
            // A raw pointer cast from a shared borrow of a mutable local
            // still uses the local's allocation after the borrow ends.
            Rvalue::Ref {
                raw,
                mutability,
                place,
                ..
            } if (self.is_runtime()
                && (place.projection.contains(&ProjectionElem::BoxDeref)
                    || place
                        .projection
                        .iter()
                        .filter(|elem| **elem == ProjectionElem::Deref)
                        .take(2)
                        .count()
                        == 2)
                || *mutability == flux_ty::Mutability::Mut
                || !place.projection.contains(&ProjectionElem::Deref)
                    && matches!(
                        body.locals[place.local].kind,
                        crate::LocalKind::User { .. } | crate::LocalKind::Param
                    )
                || *raw
                    && matches!(
                        body.locals[place.local].kind,
                        crate::LocalKind::User { .. } | crate::LocalKind::Param
                    )
                || !*raw
                    && place.projection.is_empty()
                    && matches!(body.locals[place.local].kind, crate::LocalKind::User { .. })
                    && self.interior_cell(body.locals[place.local].ty.subst(generics))
                || self.reborrows_frame(body, locals, generics, place, range)
                || locals
                    .get(place.local.index())
                    .and_then(Option::as_ref)
                    .is_some_and(|value| {
                        Self::is_frame_pointer(value) || matches!(value, Value::Memory { .. })
                    })
                || self
                    .local_borrows
                    .last()
                    .and_then(|f| f.get(place.local.index()))
                    .copied()
                    .flatten()
                    .is_some_and(|o| self.frame_memory.contains_key(&o.token)))
                && (self.is_runtime()
                    || !matches!(
                        locals.get(place.local.index()),
                        Some(Some(Value::Static(_) | Value::StaticPart { .. }))
                    )) =>
            {
                self.frame_address(body, locals, generics, place, *raw, *mutability, range)
            }
            Rvalue::Ref {
                raw,
                mutability,
                place,
                ..
            } if *raw || *mutability == flux_ty::Mutability::Not => {
                if (self.is_runtime() || place.projection.first() == Some(&ProjectionElem::Deref))
                    && let Some(deref) = place
                        .projection
                        .iter()
                        .rposition(|p| *p == ProjectionElem::Deref)
                {
                    let projection = &place.projection[deref + 1..];
                    let nested = if deref != 0 {
                        // A reference stored in a static/aggregate carries the
                        // referent's own allocation, independently of its container.
                        let mut pointer_place = place.clone();
                        pointer_place.projection = place.projection[..deref].to_vec().into();
                        let source = body.place_ty(&pointer_place, self.sigs).subst(generics);
                        let pointer = self.operand(
                            body,
                            locals,
                            generics,
                            &Operand::Copy(pointer_place),
                            range,
                        )?;
                        if projection.is_empty() {
                            if !*raw {
                                match &pointer {
                                    Value::PointerView {
                                        pointer,
                                        source,
                                        target,
                                    } => {
                                        self.validate_reference(pointer, *source, *target, range)?;
                                    }
                                    _ => {
                                        self.validate_reference(&pointer, source, source, range)?;
                                    }
                                }
                            }
                            return Ok(pointer);
                        }
                        Some((pointer, source))
                    } else {
                        None
                    };
                    let (pointer, source) = match &nested {
                        Some((pointer, source)) => (Some(pointer), *source),
                        None => (
                            locals.get(place.local.index()).and_then(Option::as_ref),
                            body.locals[place.local].ty.subst(generics),
                        ),
                    };
                    if !projection.is_empty()
                        && let Some(
                            value @ (Value::Ref(_)
                            | Value::InteriorRef(_)
                            | Value::FramePointer { .. }
                            | Value::PointerView { .. }
                            | Value::PointerOffset { .. }),
                        ) = pointer
                    {
                        let pointee = body.place_ty(place, self.sigs).subst(generics);
                        let target = if *raw {
                            Ty::raw_ptr(*mutability, pointee)
                        } else {
                            Ty::new(TyKind::Ref(*mutability, pointee))
                        };
                        let value = self.projected_address(
                            value.clone(),
                            source,
                            projection,
                            locals,
                            target,
                            range,
                        )?;
                        if !*raw {
                            self.validate_reference(&value, target, target, range)?;
                        }
                        return Ok(value);
                    }
                    if projection.is_empty()
                        && let Some(Value::DynPointer {
                            pointer,
                            concrete,
                            object,
                            ..
                        }) = pointer
                    {
                        return Ok(Value::DynPointer {
                            pointer: pointer.clone(),
                            concrete: *concrete,
                            object: *object,
                            mutable: *mutability,
                        });
                    }
                    if projection.is_empty()
                        && let Some(
                            value @ (Value::PointerView { .. } | Value::PointerOffset { .. }),
                        ) = pointer
                    {
                        if !*raw
                            && let Value::PointerView {
                                pointer,
                                source,
                                target,
                            } = value
                        {
                            self.validate_reference(pointer, *source, *target, range)?;
                        }
                        if !*raw && let Value::PointerOffset { target, .. } = value {
                            self.validate_reference(value, *target, *target, range)?;
                        }
                        let pointee = body.place_ty(place, self.sigs).subst(generics);
                        return Ok(pointer_view(
                            value.clone(),
                            source,
                            if *raw {
                                Ty::raw_ptr(*mutability, pointee)
                            } else {
                                Ty::new(TyKind::Ref(flux_ty::Mutability::Not, pointee))
                            },
                        ));
                    }
                    let origin = match pointer {
                        Some(Value::Static(id)) => Some((*id, Vec::new())),
                        Some(Value::StaticPart { id, path }) => Some((*id, path.to_vec())),
                        _ => None,
                    };
                    if let Some((id, mut path)) = origin {
                        let view = self.projection_type(source, &[ProjectionElem::Deref]);
                        let stored =
                            static_path_type(self.items, self.sigs, self.sigs.consts[id], &path)
                                .map(|ty| {
                                    flux_solve::traits::normalize(self.items, self.sigs, &[], ty)
                                });
                        let compatible = stored == Some(view)
                            || matches!((stored.map(Ty::kind), view.kind()),
                                (Some(TyKind::Array(a, _)), TyKind::Slice(b)) if a == b);
                        if !compatible {
                            return Err(error(range, "reborrowing reinterpreted static pointers in constants is not supported yet".into()));
                        }
                        for p in projection {
                            path.push(match *p {
                                ProjectionElem::Field(i) => StaticProjection::Field(i),
                                ProjectionElem::Downcast(i) => StaticProjection::Downcast(i),
                                ProjectionElem::Index(local) => {
                                    StaticProjection::Index(index(locals, local, range)? as u64)
                                }
                                ProjectionElem::ConstantIndex {
                                    offset, from_end, ..
                                } => {
                                    let stored = static_path_type(
                                        self.items,
                                        self.sigs,
                                        self.sigs.consts[id],
                                        &path,
                                    );
                                    let Some(TyKind::Array(_, len)) = stored.map(Ty::kind) else {
                                        return Err(error(
                                            range,
                                            "static slice projections are not supported yet".into(),
                                        ));
                                    };
                                    let len = len.as_usize().ok_or_else(|| {
                                        error(range, "unknown static array length".into())
                                    })?;
                                    StaticProjection::Index(if from_end {
                                        len - u64::from(offset)
                                    } else {
                                        u64::from(offset)
                                    })
                                }
                                ProjectionElem::Subslice { from, to, from_end } => {
                                    let len = static_path_type(
                                        self.items,
                                        self.sigs,
                                        self.sigs.consts[id],
                                        &path,
                                    )
                                    .and_then(Ty::array_len)
                                    .ok_or_else(|| {
                                        error(range, "unknown static array length".into())
                                    })?;
                                    let end = if from_end {
                                        len.checked_sub(u64::from(to))
                                    } else {
                                        Some(u64::from(to))
                                    };
                                    let len = end
                                        .filter(|&end| end <= len)
                                        .and_then(|end| end.checked_sub(u64::from(from)))
                                        .ok_or_else(|| {
                                            error(range, "static subslice is out of bounds".into())
                                        })?;
                                    StaticProjection::Subslice {
                                        from: u64::from(from),
                                        len,
                                    }
                                }
                                _ => {
                                    return Err(error(
                                        range,
                                        "nested static address projections are not supported yet"
                                            .into(),
                                    ));
                                }
                            });
                        }
                        if !*raw {
                            let target = body.place_ty(place, self.sigs).subst(generics);
                            self.check_static_address(id, &path, target, range)?;
                        }
                        return Ok(if path.is_empty() {
                            Value::Static(id)
                        } else {
                            Value::StaticPart {
                                id,
                                path: path.into(),
                            }
                        });
                    }
                }
                let mut origin = BorrowOrigin::default();
                let value = {
                    let root = locals[place.local.index()]
                        .as_ref()
                        .ok_or_else(|| error(range, "use of an uninitialized value".into()))?;
                    let mut reader = |value: &Value, read, range| match read {
                        ProjectionRead::Pointer(..) if let Value::ByteFill { ty, byte } = value => {
                            self.expand_byte_fill(*ty, *byte, range)
                        }
                        ProjectionRead::Pointer(source, target)
                            if matches!(value, Value::Static(_) | Value::StaticPart { .. }) =>
                        {
                            self.pointer_value(value, source, target, range)
                        }
                        ProjectionRead::UnionField { field, remaining } => {
                            let prefix = &place.projection[..place.projection.len() - remaining];
                            let ty = self.projection_type(
                                body.locals[place.local].ty.subst(generics),
                                prefix,
                            );
                            self.read_union_field(value, ty, field, range)
                        }
                        _ => Err(unsupported_view(range)),
                    };
                    project_with_reader(
                        locals,
                        root,
                        &place.projection,
                        range,
                        &mut origin,
                        &mut reader,
                    )?
                };
                let ty = body.place_ty(place, self.sigs).subst(generics);
                // Keep temporary UnsafeCell borrows within the supported constant rules.
                if !self.is_runtime() && self.inline_lang(&value, ty, &["unsafe_cell"]) {
                    return Err(error(
                        range,
                        "borrowing UnsafeCell in constants is not supported yet".into(),
                    ));
                }
                if !place.projection.contains(&ProjectionElem::Deref)
                    && body.locals[place.local].kind.is_temp()
                {
                    let flags = self.temporary_flags(body)[place.local.index()];
                    let promoted = flags & 2 != 0
                        || (flags & 1 != 0
                            && !self.inline_interior(&value, ty)
                            && !flux_solve::traits::needs_drop(self.items, self.sigs, &[], ty));
                    if !promoted {
                        return self.frame_address(
                            body,
                            locals,
                            generics,
                            place,
                            *raw,
                            *mutability,
                            range,
                        );
                    }
                }
                Ok(if origin.interior || self.inline_interior(&value, ty) {
                    Value::InteriorRef(Arc::new(value))
                } else {
                    Value::Ref(Arc::new(value))
                })
            }
            // Reborrowing a promoted empty array or slice cannot mutate a
            // stored value. Keep the mutable-reference restriction for every
            // other pointee and for borrows of local array storage.
            Rvalue::Ref { place, .. }
                if place.projection.len() == 1
                    && place.projection.first() == Some(&ProjectionElem::Deref)
                    && match body.place_ty(place, self.sigs).subst(generics).kind() {
                        TyKind::Array(_, len) => len.as_usize() == Some(0),
                        TyKind::Slice(_) => true,
                        _ => false,
                    } =>
            {
                let value =
                    self.operand(body, locals, generics, &Operand::Copy(place.clone()), range)?;
                match value {
                    Value::Aggregate(ref fields) if fields.is_empty() => {
                        Ok(Value::Ref(Arc::new(value)))
                    }
                    _ => Err(error(
                        range,
                        "mutable references in constants are not supported yet".to_owned(),
                    )),
                }
            }
            // A reference to an array as one to a slice holds the same
            // elements.
            Rvalue::Unsize(op, to) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let to =
                    flux_solve::traits::normalize(self.items, self.sigs, &[], to.subst(generics));
                let from = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(op, self.sigs).subst(generics),
                );
                if self.is_runtime()
                    && (flux_ty::nonnull_pointee(self.items, to).is_some()
                        || pointer_pointee(to).is_some_and(|ty| {
                            matches!(ty.kind(), TyKind::Adt(..))
                                && self.sigs.metadata(ty) == flux_ty::Metadata::Length
                                && pointer_pointee(from).is_some_and(|source| {
                                    self.sigs.structural_tail(source).array_len().is_some()
                                })
                        })
                        || flux_solve::box_pointee(to).is_some_and(|ty| {
                            matches!(
                                self.sigs.metadata(ty),
                                flux_ty::Metadata::VTable | flux_ty::Metadata::Length
                            )
                        }))
                {
                    return self.runtime_unsize_owned(value, from, to, range);
                }
                if flux_ty::nonnull_pointee(self.items, to).is_some() {
                    return Err(error(
                        range,
                        "NonNull unsizing in constants is not supported yet".into(),
                    ));
                }
                if flux_solve::box_pointee(to)
                    .is_some_and(|ty| self.sigs.metadata(ty) == flux_ty::Metadata::VTable)
                {
                    return Err(error(
                        range,
                        "boxed trait object constant evaluation is not supported yet".into(),
                    ));
                }
                if let Some(view) = self.frame_slice_view(&value, from, to, range)? {
                    return Ok(view);
                }
                if let Some(object) = pointer_pointee(to)
                    .filter(|&ty| self.sigs.metadata(ty) == flux_ty::Metadata::VTable)
                {
                    let mutable = match to.kind() {
                        TyKind::Ref(m, _) | TyKind::RawPtr(m, _) => m,
                        _ => unreachable!(),
                    };
                    return match value {
                        Value::DynPointer {
                            pointer, concrete, ..
                        } => Ok(Value::DynPointer {
                            pointer,
                            concrete,
                            object,
                            mutable,
                        }),
                        Value::Ref(_)
                        | Value::Static(_)
                        | Value::StaticPart { .. }
                        | Value::FramePointer { .. }
                        | Value::InteriorRef(_)
                        | Value::PointerView { .. }
                        | Value::PointerOffset { .. } => {
                            let concrete =
                                pointer_pointee(from).ok_or_else(|| unsupported_view(range))?;
                            if self.sigs.metadata(concrete) == flux_ty::Metadata::VTable
                                || flux_solve::object_unsize(self.sigs, concrete, object).is_none()
                            {
                                return Err(unsupported_view(range));
                            }
                            Ok(Value::DynPointer {
                                pointer: Arc::new(value),
                                concrete,
                                object,
                                mutable,
                            })
                        }
                        Value::RawAddr(_) if matches!(to.kind(), TyKind::RawPtr(..)) => {
                            let concrete =
                                pointer_pointee(from).ok_or_else(|| unsupported_view(range))?;
                            if self.sigs.metadata(concrete) == flux_ty::Metadata::VTable
                                || flux_solve::object_unsize(self.sigs, concrete, object).is_none()
                            {
                                return Err(unsupported_view(range));
                            }
                            Ok(Value::DynPointer {
                                pointer: Arc::new(value),
                                concrete,
                                object,
                                mutable,
                            })
                        }
                        _ => Err(error(
                            range,
                            "trait object pointer representation is not supported in constants"
                                .into(),
                        )),
                    };
                }
                if let Value::PointerOffset {
                    pointer,
                    source,
                    offset,
                    ..
                } = &value
                {
                    if let (Some(TyKind::Array(element, count)), Some(TyKind::Slice(target))) = (
                        pointer_pointee(from).map(Ty::kind),
                        pointer_pointee(to).map(Ty::kind),
                    ) && element == target
                        && let Some(len) = count.as_usize()
                    {
                        return Ok(Value::PointerOffset {
                            pointer: pointer.clone(),
                            source: *source,
                            offset: *offset,
                            target: to,
                            len: Some(len),
                        });
                    }
                    return Err(unsupported_view(range));
                }
                if matches!(value, Value::PointerView { .. })
                    && let (Some(TyKind::Array(element, count)), Some(TyKind::Slice(target))) = (
                        pointer_pointee(from).map(Ty::kind),
                        pointer_pointee(to).map(Ty::kind),
                    )
                    && element == target
                    && let Some(len) = count.as_usize()
                {
                    let (pointer, source, offset) = self.pointer_origin(value, from, range)?;
                    let view = Value::PointerOffset {
                        pointer: Arc::new(pointer),
                        source,
                        offset,
                        target: to,
                        len: Some(len),
                    };
                    return self.slice_from_pointer(view, from, len, to, range);
                }
                if matches!(value, Value::RawAddr(_) | Value::PointerView { .. }) {
                    return Err(error(
                        range,
                        "unsizing raw addresses or reinterpreted pointers in constants is not supported yet".into(),
                    ));
                }
                Ok(value)
            }
            Rvalue::Subslice { slice, start, end } => {
                let mutable = matches!(
                    body.operand_ty(slice, self.sigs).subst(generics).kind(),
                    TyKind::Ref(flux_ty::Mutability::Mut, _)
                        | TyKind::RawPtr(flux_ty::Mutability::Mut, _)
                );
                let value = self.operand(body, locals, generics, slice, range)?;
                let start = self.operand(body, locals, generics, start, range)?;
                let end = self.operand(body, locals, generics, end, range)?;
                let (Value::Int { bits: start, .. }, Value::Int { bits: end, .. }) = (start, end)
                else {
                    return Err(error(
                        range,
                        "constant subslice bounds must be integers".into(),
                    ));
                };
                let source_ty = flux_solve::traits::normalize(
                    self.items,
                    self.sigs,
                    &[],
                    body.operand_ty(slice, self.sigs).subst(generics),
                );
                self.subslice_value(
                    value,
                    start as usize,
                    end as usize,
                    source_ty,
                    mutable,
                    range,
                )
            }
            Rvalue::Ref { .. } => Err(error(
                range,
                "mutable references in constants are not supported yet".to_owned(),
            )),
            Rvalue::Cast(op, to) => {
                let value = self.operand(body, locals, generics, op, range)?;
                let from = body.operand_ty(op, self.sigs).subst(generics);
                let target = to.subst(generics);
                if self.is_runtime() {
                    if let Value::DynPointer {
                        pointer,
                        concrete,
                        mutable,
                        ..
                    } = &value
                        && let TyKind::RawPtr(_, pointee) = target.kind()
                        && !self.sigs.is_unsized(pointee)
                    {
                        return Ok(pointer_view(
                            (**pointer).clone(),
                            Ty::raw_ptr(*mutable, *concrete),
                            target,
                        ));
                    }
                    if pointer_pointee(from).is_some_and(|pointee| self.interior_cell(pointee))
                        && matches!(target.kind(), TyKind::RawPtr(flux_ty::Mutability::Mut, _))
                        && let Some(pointer) =
                            self.runtime_cell_cast(&value, from, target, range)?
                    {
                        return Ok(pointer);
                    }
                    if (from.is_pointer() || matches!(from.kind(), TyKind::FnPtr(_)))
                        && let Some(ty) = target.scalar_int()
                    {
                        let bits = self.runtime_address(value, from, true, range)?;
                        return Ok(Value::Int {
                            bits: truncate(u128::from(bits), ty),
                            ty,
                        });
                    }
                    if let Value::Int { bits, ty } = value
                        && matches!(target.kind(), TyKind::RawPtr(_, pointee) if !self.sigs.is_unsized(pointee))
                    {
                        return Ok(self.runtime_from_address(sign_extend(bits, ty) as u64, target));
                    }
                }
                if let Some(view) =
                    self.frame_slice_view(&value, from, to.subst(generics), range)?
                {
                    return Ok(view);
                }
                // A pointer as another points to the same value.
                if to.is_pointer() {
                    if matches!(to.kind(), TyKind::RawPtr(_, inner) if self.sigs.is_unsized(inner))
                        && matches!(value, Value::Int { .. } | Value::RawAddr(_))
                    {
                        return Err(error(
                            range,
                            "unsizing raw addresses or reinterpreted pointers in constants is not supported yet".into(),
                        ));
                    }
                    return match value {
                        Value::Int { bits, ty } if matches!(to.kind(), TyKind::RawPtr(..)) => {
                            Ok(Value::RawAddr(
                                truncate(sign_extend(bits, ty) as u128, IntTy::Usize) as u64,
                            ))
                        }
                        Value::Function(_)
                        | Value::DynPointer { .. }
                        | Value::RawAddr(_)
                        | Value::Ref(_)
                        | Value::InteriorRef(_)
                        | Value::Static(_)
                        | Value::StaticPart { .. }
                        | Value::PointerOffset { .. }
                        | Value::PointerView { .. }
                        | Value::FramePointer { .. } => Ok(pointer_view(
                            value,
                            flux_solve::traits::normalize(
                                self.items,
                                self.sigs,
                                &[],
                                body.operand_ty(op, self.sigs).subst(generics),
                            ),
                            flux_solve::traits::normalize(
                                self.items,
                                self.sigs,
                                &[],
                                to.subst(generics),
                            ),
                        )),
                        _ => Err(error(
                            range,
                            "integers cast to pointers in constants are not supported yet"
                                .to_owned(),
                        )),
                    };
                }
                if let Value::Function(_)
                | Value::DynPointer { .. }
                | Value::Ref(_)
                | Value::InteriorRef(_)
                | Value::Static(_)
                | Value::StaticPart { .. }
                | Value::RawAddr(_)
                | Value::PointerOffset { .. }
                | Value::PointerView { .. }
                | Value::FramePointer { .. } = value
                {
                    return Err(error(
                        range,
                        "pointers cannot be cast to integers during const eval".to_owned(),
                    ));
                }
                if let Some(result) = float_cast(&value, to.subst(generics)) {
                    return Ok(result);
                }
                let bits = match value {
                    Value::Uninit(_) => {
                        return Err(error(range, "use of an uninitialized value".into()));
                    }
                    Value::Float { .. } => unreachable!("typed numeric cast"),
                    Value::Int { bits, ty } => sign_extend(bits, ty) as u128,
                    Value::Bool(b) => u128::from(b),
                    Value::Function(_)
                    | Value::ByteFill { .. }
                    | Value::DynPointer { .. }
                    | Value::Aggregate(_)
                    | Value::Variant { .. }
                    | Value::Union { .. }
                    | Value::UnionBytes(_)
                    | Value::Memory { .. }
                    | Value::Static(_)
                    | Value::StaticPart { .. }
                    | Value::RawAddr(_)
                    | Value::Ref(_)
                    | Value::InteriorRef(_)
                    | Value::PointerOffset { .. }
                    | Value::PointerView { .. }
                    | Value::FramePointer { .. } => {
                        return Err(error(
                            range,
                            "this constant value cannot be cast to a scalar".into(),
                        ));
                    }
                };
                let to = to.scalar_int().expect("casts are to integers or `char`");
                Ok(Value::Int {
                    bits: truncate(bits, to),
                    ty: to,
                })
            }
            Rvalue::UnaryOp(op, operand) => {
                match (op, self.operand(body, locals, generics, operand, range)?) {
                    (UnOp::Neg, Value::Float { bits, ty }) => Ok(Value::Float {
                        bits: bits ^ (1u64 << (ty.bits() - 1)),
                        ty,
                    }),
                    (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    (UnOp::Not, Value::Int { bits, ty }) => Ok(Value::Int {
                        bits: truncate(!bits, ty),
                        ty,
                    }),
                    (UnOp::Neg, value @ Value::Int { bits, ty }) => {
                        if ty.is_signed() && bits == min_bits(ty) && !wrapping {
                            return Err(error(
                                range,
                                format!(
                                    "attempt to negate `{}`, which would overflow",
                                    show(&value)
                                ),
                            ));
                        }
                        Ok(Value::Int {
                            bits: truncate(bits.wrapping_neg(), ty),
                            ty,
                        })
                    }
                    _ => unreachable!("type checking allows no other unary operations"),
                }
            }
            Rvalue::BinaryOp(op, l, r) => {
                let pointer = body.operand_ty(l, self.sigs).subst(generics);
                if matches!(pointer.kind(), TyKind::RawPtr(..)) {
                    if self.is_runtime() {
                        let left = self.operand(body, locals, generics, l, range)?;
                        let right = self.operand(body, locals, generics, r, range)?;
                        return self.runtime_pointer_cmp(*op, left, right, pointer, range);
                    }
                    return Err(error(
                        range,
                        "pointers cannot be reliably compared during const eval".into(),
                    ));
                }
                let l = self.operand(body, locals, generics, l, range)?;
                let r = self.operand(body, locals, generics, r, range)?;
                let result = if wrapping {
                    wrapping_binary(*op, &l, &r)
                } else {
                    binary(*op, &l, &r)
                };
                result.map_err(|message| error(range, message))
            }
        }
    }
}

fn error(range: TextRange, message: String) -> EvalError {
    EvalError {
        range,
        message,
        nested: false,
        cycle: None,
    }
}

fn unsupported_view(range: TextRange) -> EvalError {
    error(
        range,
        "this pointer reinterpretation in constants is not supported yet".into(),
    )
}

fn pointer_pointee(ty: Ty) -> Option<Ty> {
    match ty.kind() {
        TyKind::Ref(_, pointee) | TyKind::RawPtr(_, pointee) => Some(pointee),
        _ => None,
    }
}

fn pointer_view(value: Value, source: Ty, target: Ty) -> Value {
    if matches!(value, Value::RawAddr(_)) {
        return value;
    }
    let (pointer, source) = match value {
        Value::PointerView {
            pointer, source, ..
        } => (pointer, source),
        value => (Arc::new(value), source),
    };
    let stored = pointer_pointee(source);
    let viewed = pointer_pointee(target);
    // A str and its byte slice have the same initialized storage and length.
    // The reverse direction still needs UTF-8 validation when referenced.
    let bytes_of_str = matches!((stored.map(Ty::kind), viewed.map(Ty::kind)),
        (Some(TyKind::Str), Some(TyKind::Slice(elem))) if elem == Ty::int(IntTy::U8));
    if stored == viewed || bytes_of_str {
        (*pointer).clone()
    } else {
        Value::PointerView {
            pointer,
            source,
            target,
        }
    }
}

/// `e`, from a constant used at `range`: reported there if it is a
/// cycle, which is reported at every constant in it, or the depth
/// limit, reported once, at the `outermost` constant; otherwise the
/// constant's own. A cycle through a discriminant is reported at it.
fn used(e: EvalError, range: TextRange, outermost: bool) -> EvalError {
    if e.cycle.is_some() {
        return e;
    }
    let nested = if e.message.starts_with("queries overflow") {
        !outermost
    } else {
        !e.message.starts_with("cycle detected")
    };
    EvalError { range, nested, ..e }
}

/// `e`, from inside a call: reported at the call, unless it is a cycle
/// through a discriminant.
fn at_call(e: EvalError, range: TextRange) -> EvalError {
    if e.cycle.is_some() {
        e
    } else {
        EvalError { range, ..e }
    }
}

/// The value of the index in `local`, checked against the length before.
fn index(
    locals: &[Option<Value>],
    local: crate::Local,
    range: TextRange,
) -> Result<usize, EvalError> {
    match &locals[local.index()] {
        Some(Value::Int { bits, .. }) => Ok(*bits as usize),
        Some(Value::Memory { bytes, .. }) => Ok(bytes.read_bits(0, 8, range)? as usize),
        _ => Err(error(range, "use of an uninitialized value".into())),
    }
}

/// Physical source-field index for repeated typed reads. Sorting once avoids
/// rescanning every field for each element of a reinterpreted aggregate.
struct MemoryField {
    at: u64,
    end: u64,
    index: u32,
    ty: Ty,
}

/// Identity of readonly frame storage. Kept separate from copied value data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalOrigin {
    token: u64,
    mutable: bool,
}

#[derive(Default)]
struct BorrowOrigin {
    interior: bool,
}

#[cfg(test)]
fn read(locals: &[Option<Value>], place: &Place, range: TextRange) -> Result<Value, EvalError> {
    read_with_origin(locals, place, range, &mut BorrowOrigin::default())
}

#[cfg(test)]
fn read_with_origin(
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
fn project(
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
fn project_with_origin(
    locals: &[Option<Value>],
    value: &Value,
    projection: &[ProjectionElem],
    range: TextRange,
    origin: &mut BorrowOrigin,
) -> Result<Value, EvalError> {
    let mut reader = |_: &Value, _: ProjectionRead, range| Err(unsupported_view(range));
    project_with_reader(locals, value, projection, range, origin, &mut reader)
}

enum ProjectionRead {
    Pointer(Ty, Ty),
    UnionField { field: u32, remaining: usize },
}

type ViewReader<'a> = dyn FnMut(&Value, ProjectionRead, TextRange) -> Result<Value, EvalError> + 'a;

fn project_with_reader(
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

fn write(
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
fn integer_bits(intrinsic: flux_hir::Intrinsic, bits: u128, ty: IntTy) -> Value {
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
fn float_unary(intrinsic: flux_hir::Intrinsic, bits: u64, ty: flux_ty::FloatTy) -> Value {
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

fn min_bits(ty: IntTy) -> u128 {
    1u128 << (ty.bits() - 1)
}

fn min_value(ty: IntTy) -> i128 {
    if ty.bits() == 128 {
        i128::MIN
    } else {
        -(1i128 << (ty.bits() - 1))
    }
}

fn max_value(ty: IntTy) -> i128 {
    if ty.bits() == 128 {
        i128::MAX
    } else {
        (1i128 << (ty.bits() - 1)) - 1
    }
}

/// The text of `value`, a `str` behind references, if it is one.
fn str_value(value: &Value) -> Option<String> {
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
fn constant_index(len: usize, offset: u32, from_end: bool) -> usize {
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

fn float_binary(op: BinOp, l: &Value, r: &Value) -> Option<Value> {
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

impl<'a> Evaluator<'a> {
    /// Uses immutable checked templates on demand, including shared built-ins.
    pub fn with_provider(mut self, imported: &'a crate::imported::ImportedMir) -> Self {
        self.imported_provider = Some(imported);
        self.with_imported(&imported.mir().const_values, &imported.mir().discriminants)
    }

    /// Uses indexed function bodies during monomorphization and code generation.
    pub fn with_file_mir(mut self, mir: &'a crate::FileMir) -> Self {
        self.mir_provider = Some(mir);
        self.with_imported(&mir.const_values, &mir.discriminants)
    }

    /// Reuses checked dependency values before requesting initializer MIR.
    /// Generic values absent from the snapshot still evaluate their MIR templates.
    pub fn with_imported(
        mut self,
        values: &'a ConstValues,
        discriminants: &'a crate::Discriminants,
    ) -> Self {
        self.imported_values = Some(values);
        self.imported_discriminants = Some(discriminants);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(bits: u128) -> Value {
        Value::Int {
            bits,
            ty: IntTy::I32,
        }
    }

    #[test]
    fn aggregate_clones_share_storage_until_nested_projection_writes() {
        let row = Value::Aggregate(vec![int(1), int(2)].into());
        let cached = Value::Aggregate(vec![row.clone(), row].into());
        let Value::Aggregate(original) = &cached else {
            unreachable!()
        };
        let mut locals = vec![Some(cached.clone()), Some(int(1))];
        let Some(Value::Aggregate(copy)) = &locals[0] else {
            unreachable!()
        };
        assert!(Arc::ptr_eq(original, copy));
        let root = Place::from(crate::Local::from_raw(0));
        let place = root.index(crate::Local::from_raw(1)).field(0);
        let items = ItemTree::default();
        let sigs = Signatures::default();
        let functions = ArenaMap::default();
        let consts = ArenaMap::default();
        let mut evaluator = Evaluator::new(&items, &sigs, &functions, &consts, &|_| String::new());
        write(
            &mut evaluator,
            &mut locals,
            &place,
            int(9),
            TextRange::default(),
        )
        .unwrap();
        assert_eq!(read(&locals, &place, TextRange::default()).unwrap(), int(9));
        assert_eq!(
            project(&locals, &cached, &place.projection, TextRange::default()).unwrap(),
            int(1)
        );
        // Mutating one repeated row must not change its sibling.
        assert_eq!(
            read(&locals, &root.field(0).field(0), TextRange::default()).unwrap(),
            int(1)
        );
        let Some(Value::Aggregate(copy)) = &locals[0] else {
            unreachable!()
        };
        assert!(!Arc::ptr_eq(original, copy));
        let (Value::Aggregate(left), Value::Aggregate(right)) = (&original[0], &copy[0]) else {
            unreachable!()
        };
        assert!(Arc::ptr_eq(left, right));
    }

    #[test]
    fn reference_clones_share_pointee_and_empty_values_share_storage() {
        let value = Value::Ref(Arc::new(Value::Aggregate(vec![int(7)].into())));
        let Value::Ref(original) = &value else {
            unreachable!()
        };
        let Value::Ref(copy) = value.clone() else {
            unreachable!()
        };
        assert!(Arc::ptr_eq(original, &copy));
        let Value::Aggregate(first) = Value::unit() else {
            unreachable!()
        };
        let Value::Aggregate(second) = Value::unit() else {
            unreachable!()
        };
        assert!(Arc::ptr_eq(&first, &second));
    }
}
