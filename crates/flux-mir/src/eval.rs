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
mod pointers;
mod promote;
mod rvalue;
mod value;

use pointers::{index, pointer_pointee, pointer_view, unsupported_view};
use value::{
    BorrowOrigin, MemoryField, ProjectionRead, float_unary, integer_bits, min_bits,
    project_static_value, project_with_reader, str_value, write,
};
pub use value::{
    ConstValues, EvalError, LocalOrigin, StaticProjection, Value, binary, show, sign_extend,
    static_path_type, truncate, wrapping_binary,
};
pub(crate) use value::{float_cast, keeps_array_fill};
#[cfg(test)]
use value::{project, read};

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
    /// Sized safely under a default 2 MiB Rust thread stack.
    static STACK_BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(1 << 20) };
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

/// Reusable evaluation cache across incremental `lens` rounds.
#[derive(Default)]
pub(crate) struct EvalCache {
    values: FxHashMap<ConstInstance, Value>,
    discriminants: FxHashMap<flux_hir::StructId, Box<[u128]>>,
    view_layouts: FxHashMap<Ty, Rc<crate::layout::Layout>>,
    view_fields: FxHashMap<(Ty, u32), Rc<[MemoryField]>>,
}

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
    frame_slots: Vec<Vec<(usize, u64, u64)>>,
    frame_synced_epoch: Vec<u64>,
    frame_epoch: u64,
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
            frame_synced_epoch: Vec::new(),
            frame_epoch: 1,
            next_borrow: 1,
            view_nodes: 0,
            view_layouts: FxHashMap::default(),
            view_fields: FxHashMap::default(),
            promotion_flags: FxHashMap::default(),
        }
    }

    /// Seeds this evaluator with previously succeeded values and layout caches.
    pub(crate) fn seed_cache(&mut self, cache: &mut EvalCache) {
        for (instance, value) in cache.values.drain() {
            self.values.insert(instance, Ok(value));
        }
        for (strukt, values) in cache.discriminants.drain() {
            self.discriminants.insert(strukt, Ok(values));
        }
        std::mem::swap(&mut self.view_layouts, &mut cache.view_layouts);
        std::mem::swap(&mut self.view_fields, &mut cache.view_fields);
    }

    /// Saves succeeded values and layout caches for reuse in a subsequent round.
    pub(crate) fn take_cache(&mut self, cache: &mut EvalCache) {
        for (instance, result) in self.values.drain() {
            if let Ok(value) = result {
                cache.values.insert(instance, value);
            }
        }
        for (strukt, result) in self.discriminants.drain() {
            if let Ok(values) = result {
                cache.discriminants.insert(strukt, values);
            }
        }
        std::mem::swap(&mut self.view_layouts, &mut cache.view_layouts);
        std::mem::swap(&mut self.view_fields, &mut cache.view_fields);
    }

    /// Evaluate a closed inline expression, reusing this evaluator's cached
    /// constants, discriminants, layouts, and frame buffers.
    pub(crate) fn eval_inline_constant_reused(
        &mut self,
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
        std::mem::swap(&mut evaluator.values, &mut self.values);
        std::mem::swap(&mut evaluator.discriminants, &mut self.discriminants);
        std::mem::swap(&mut evaluator.switched, &mut self.switched);
        std::mem::swap(&mut evaluator.view_layouts, &mut self.view_layouts);
        std::mem::swap(&mut evaluator.view_fields, &mut self.view_fields);
        std::mem::swap(&mut evaluator.frames, &mut self.frames);
        std::mem::swap(&mut evaluator.arguments, &mut self.arguments);
        let result = evaluator.inline_value(constant, generics, range);
        std::mem::swap(&mut evaluator.values, &mut self.values);
        std::mem::swap(&mut evaluator.discriminants, &mut self.discriminants);
        std::mem::swap(&mut evaluator.switched, &mut self.switched);
        std::mem::swap(&mut evaluator.view_layouts, &mut self.view_layouts);
        std::mem::swap(&mut evaluator.view_fields, &mut self.view_fields);
        std::mem::swap(&mut evaluator.frames, &mut self.frames);
        std::mem::swap(&mut evaluator.arguments, &mut self.arguments);
        result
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
        self.frame_synced_epoch.push(self.frame_epoch);
        let result = self.run_body(body, &mut locals, generics, depth, checked, caller_location);
        if self.is_runtime()
            && let Err(error) = &result
        {
            self.runtime_failure(body, error);
        }
        self.frame_slots.pop();
        self.frame_synced_epoch.pop();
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
                        .retain(|&(_, token, _)| token != origin.token);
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
                    let resolved =
                        flux_solve::traits::resolve_instance(self.items, self.sigs, instance);
                    let callee_data = &self.items.functions[resolved.function];
                    let location = if callee_data.track_caller {
                        (callee_data.loc.file, callee_data.def_range.start())
                    } else {
                        let file = body
                            .owner
                            .map_or(FileId::UNKNOWN, |id| self.items.functions[id].loc.file);
                        (file, range.start())
                    };
                    self.release_frame(locals);
                    let value = self.call(instance, values, depth, range, checked, location)?;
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
        if !runtime && depth >= self.depth_limit {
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
}

fn error(range: TextRange, message: String) -> EvalError {
    EvalError {
        range,
        message,
        nested: false,
        cycle: None,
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
