//! Single-threaded execution of a program's monomorphized MIR.

use std::ffi::OsString;
use std::io::Read;
use std::sync::Arc;

use flux_hir::{Diagnostic, FunctionId, Hir};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use flux_ty::{GenericArgs, IntTy, Metadata, Signatures, Ty, TyKind};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{
    BinOp, Body, Bytes, ConstId, EvalError, Evaluator, FileId, FrameAllocation, LocalOrigin,
    MAX_ELEMENTS, Value, error, pointer_pointee, pointer_view, sign_extend, truncate,
    unsupported_view, wrapping_binary,
};
use crate::mono::AtomicWord;

/// The observable result of executing a MIR program.
#[derive(Debug, Default)]
pub struct Execution {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: u8,
    pub diagnostic: Option<Diagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum AddressKey {
    Frame(u64),
    Static(ConstId),
    Frozen(usize),
    Function(flux_ty::Instance),
    Vtable(Ty, Ty),
}

pub(super) struct Runtime<'a> {
    bodies: &'a FxHashMap<flux_ty::Instance, Body>,
    args: &'a [OsString],
    environment: FxHashMap<Vec<u8>, Vec<u8>>,
    exported_statics: FxHashMap<Symbol, ConstId>,
    thread_slots: Vec<Option<Value>>,
    thread_exit: Vec<(flux_ty::Instance, Value)>,
    start: std::time::Instant,
    heap: FxHashSet<u64>,
    freed: FxHashSet<u64>,
    argv: Option<(Value, Value)>,
    errno: Option<Value>,
    failure: Option<(FileId, TextRange)>,
    unchecked_arithmetic: bool,
    exit: Option<u8>,
    output: Execution,
    addresses: FxHashMap<AddressKey, u64>,
    exposed: std::collections::BTreeMap<u64, (Value, Ty)>,
}

/// Executes the crate entry point using checked MIR and emulated foreign calls.
pub fn execute(hir: &Hir, sigs: &Signatures, mir: &crate::FileMir, args: &[OsString]) -> Execution {
    let items = &hir.items;
    let root = items.module_of(items.main_crate());
    let Some(main) = mir.bodies.iter().map(|(id, _)| id).find(|&id| {
        let f = &items.functions[id];
        f.name.as_str() == items.entry_function_name(items.main_crate())
            && f.loc.module == root
            && f.owner.is_none()
    }) else {
        let mut diagnostic = Diagnostic::new(TextRange::default(), "missing main function");
        diagnostic.file = items.modules[root].file;
        return Execution {
            status: 1,
            diagnostic: Some(diagnostic),
            ..Execution::default()
        };
    };
    let collected = match crate::mono::collect_all(hir, sigs, mir, 1) {
        Ok(collected) => collected,
        Err(diagnostic) => {
            return Execution {
                status: 1,
                diagnostic: Some(diagnostic),
                ..Execution::default()
            };
        }
    };
    let bodies: FxHashMap<_, _> = collected
        .instances
        .iter()
        .copied()
        .filter(|instance| !items.functions[instance.function].is_extern)
        .map(|instance| {
            let execution_body =
                crate::coroutine::body_of(hir, sigs, mir, instance).or_else(|| {
                    let (template, args) = mir.instance_body(items, sigs, instance)?;
                    Some(crate::mono::subst_body(hir, sigs, template, args))
                });
            let body = if let Some(mut body) = execution_body {
                crate::mono::expand_execution_intrinsics(
                    items,
                    sigs,
                    &mir.discriminants,
                    &mut body,
                );
                crate::mono::expand_drops(items, sigs, &mut body);
                body
            } else {
                crate::mono::body_of(hir, sigs, mir, instance).into_owned()
            };
            (instance, body)
        })
        .collect();
    let names = |id| items.const_name(id);
    let mut evaluator =
        Evaluator::new(items, sigs, &mir.bodies, &mir.consts, &names).with_file_mir(mir);
    evaluator.values.extend(
        collected
            .const_values
            .into_iter()
            .map(|(key, value)| (key, Ok(value))),
    );
    evaluator.runtime = Some(Runtime {
        bodies: &bodies,
        args,
        environment: std::env::vars_os()
            .map(|(key, value)| {
                (
                    key.as_encoded_bytes().to_vec(),
                    value.as_encoded_bytes().to_vec(),
                )
            })
            .collect(),
        exported_statics: items
            .consts
            .iter()
            .filter_map(|(id, data)| Some((data.export_symbol?, id)))
            .collect(),
        thread_slots: Vec::new(),
        thread_exit: Vec::new(),
        start: std::time::Instant::now(),
        heap: FxHashSet::default(),
        freed: FxHashSet::default(),
        argv: None,
        errno: None,
        failure: None,
        unchecked_arithmetic: false,
        exit: None,
        output: Execution::default(),
        addresses: FxHashMap::default(),
        exposed: std::collections::BTreeMap::new(),
    });
    let entry = &items.functions[main];
    let range = entry.name_range;
    let location = (entry.loc.file, range.start());
    let instance = flux_ty::Instance {
        function: main,
        args: &[],
    };
    let ret = flux_solve::traits::reveal(sigs, sigs[main].ret);
    let run_main = if ret != Ty::UNIT
        && ret != Ty::NEVER
        && let Some(runner) = flux_ty::entry::main_runner(items, sigs)
    {
        evaluator.call(
            flux_ty::Instance {
                function: runner,
                args: Ty::list(&[ret]),
            },
            vec![Value::Function(instance)],
            0,
            range,
            false,
            location,
        )
    } else {
        evaluator.call(instance, Vec::new(), 0, range, false, location)
    };
    let result = run_main.and_then(|value| {
        while let Some((callback, arg)) = evaluator.runtime.as_mut().unwrap().thread_exit.pop() {
            evaluator.call(callback, vec![arg], 0, range, false, location)?;
        }
        if let Some(&function) = items
            .lang_fns
            .get(&flux_intern::Symbol::intern("flush_stdout"))
            && bodies.contains_key(&flux_ty::Instance {
                function,
                args: &[],
            })
        {
            evaluator.call(
                flux_ty::Instance {
                    function,
                    args: &[],
                },
                Vec::new(),
                0,
                range,
                false,
                location,
            )?;
        }
        Ok(value)
    });
    let mut runtime = evaluator.runtime.take().expect("runtime was installed");
    if let Some(status) = runtime.exit {
        runtime.output.status = status;
    } else {
        match result {
            Ok(Value::Int { bits, .. }) => runtime.output.status = bits as u8,
            Ok(_) => {}
            Err(error) => {
                let (file, range) = runtime.failure.unwrap_or((entry.loc.file, error.range));
                let message = match error.message.as_str() {
                    "entering unreachable code" if runtime.unchecked_arithmetic => {
                        "arithmetic precondition violated".into()
                    }
                    "unaligned constant pointer write" => "misaligned write".into(),
                    "unaligned reference or pointer read in constant" => "misaligned read".into(),
                    "inline assembly is not allowed in constants" => {
                        "inline assembly is unsupported".into()
                    }
                    "constant writes require mutable local storage" => {
                        "write requires mutable storage".into()
                    }
                    message => message
                        .replace(" in constant value", "")
                        .replace("constant pointer ", "pointer "),
                };
                let mut diagnostic = Diagnostic::new(range, message);
                diagnostic.file = file;
                runtime.output.diagnostic = Some(diagnostic);
                runtime.output.status = 1;
            }
        }
    }
    runtime.output
}

impl<'a> Evaluator<'a> {
    pub(super) fn is_runtime(&self) -> bool {
        self.runtime.is_some() && self.in_progress.is_empty() && self.inline_depth == 0
    }

    pub(super) fn runtime_linked_static(&self, id: ConstId) -> ConstId {
        if let Some(runtime) = &self.runtime
            && self.in_progress.is_empty()
            && self.inline_depth == 0
            && let Some(symbol) = self.items.consts[id].extern_symbol
            && let Some(&definition) = runtime.exported_statics.get(&symbol)
            && self.sigs.consts[definition] == self.sigs.consts[id]
        {
            return definition;
        }
        id
    }

    pub(super) fn runtime_place_pointer(
        &self,
        pointer: Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<(Value, Ty), EvalError> {
        let Some(pointee) = flux_solve::box_pointee(ty) else {
            return Ok((pointer, ty));
        };
        // Box owns a Unique, which wraps a NonNull holding the data pointer.
        let mut field = &pointer;
        while let Value::Aggregate(fields) = field {
            field = fields
                .first()
                .ok_or_else(|| error(range, "invalid box".into()))?;
        }
        Ok((
            field.clone(),
            Ty::raw_ptr(flux_ty::Mutability::Mut, pointee),
        ))
    }

    pub(super) fn runtime_unsize_owned(
        &mut self,
        mut value: Value,
        from: Ty,
        to: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if from == to {
            return Ok(value);
        }
        if let (Some(concrete), Some(pointee)) = (pointer_pointee(from), pointer_pointee(to)) {
            if self.sigs.metadata(pointee) == Metadata::VTable
                && let TyKind::RawPtr(mutable, _) = to.kind()
            {
                let (pointer, concrete) = match value {
                    Value::DynPointer {
                        pointer, concrete, ..
                    } => (pointer, concrete),
                    value => (Arc::new(value), concrete),
                };
                return Ok(Value::DynPointer {
                    pointer,
                    concrete,
                    object: pointee,
                    mutable,
                });
            }
            if self.sigs.metadata(pointee) == Metadata::Length
                && let Some(len) = self.sigs.structural_tail(concrete).array_len()
            {
                let (pointer, source, offset) = self.pointer_origin(value, from, range)?;
                return Ok(Value::PointerOffset {
                    pointer: Arc::new(pointer),
                    source,
                    offset,
                    target: to,
                    len: Some(len),
                });
            }
        }
        let (Some(source), Some(target)) = (
            flux_solve::fields(self.sigs, from),
            flux_solve::fields(self.sigs, to),
        ) else {
            return Err(error(range, "unsupported owned pointer unsizing".into()));
        };
        let Value::Aggregate(fields) = &mut value else {
            return Err(error(range, "invalid owned pointer representation".into()));
        };
        for ((field, &from), &to) in Arc::make_mut(fields).iter_mut().zip(source).zip(target) {
            if from != to {
                *field = self.runtime_unsize_owned(field.clone(), from, to, range)?;
            }
        }
        Ok(value)
    }

    pub(super) fn runtime_body(&self, instance: flux_ty::Instance) -> Option<&'a Body> {
        self.runtime.as_ref()?.bodies.get(&instance)
    }

    pub(super) fn runtime_virtual_call(
        &self,
        instance: flux_ty::Instance,
        receiver: &mut Value,
        range: TextRange,
    ) -> Result<flux_ty::Instance, EvalError> {
        let Some(slot) =
            crate::vtable::method_index(self.items, self.sigs, instance.function, instance.args)
        else {
            return Ok(instance);
        };
        // A dispatchable receiver may wrap the object pointer, as Pin and Box do.
        fn take_vtable(receiver: &mut Value) -> Option<(Ty, Ty)> {
            match receiver {
                Value::DynPointer {
                    pointer,
                    concrete,
                    object,
                    ..
                } => {
                    let vtable = (*concrete, *object);
                    *receiver = (**pointer).clone();
                    Some(vtable)
                }
                Value::Aggregate(fields) => {
                    Arc::make_mut(fields).iter_mut().rev().find_map(take_vtable)
                }
                _ => None,
            }
        }
        let (concrete, object) =
            take_vtable(receiver).ok_or_else(|| error(range, "invalid virtual receiver".into()))?;
        let entries = crate::vtable::entries(self.items, self.sigs, object, concrete);
        let Some(crate::vtable::Entry::Method(method)) = entries.get(slot - crate::vtable::HEADER)
        else {
            return Err(error(range, "invalid virtual method".into()));
        };
        Ok(*method)
    }

    pub(super) fn runtime_failure(&mut self, body: &Body, error: &EvalError) {
        if let Some(runtime) = &mut self.runtime
            && let Some(id) = body.owner
        {
            let name = self.items.functions[id].name.as_str();
            runtime.unchecked_arithmetic |= matches!(
                name,
                "unchecked_add"
                    | "unchecked_sub"
                    | "unchecked_mul"
                    | "unchecked_shl"
                    | "unchecked_shr"
            );
            if !error.range.is_empty() {
                runtime
                    .failure
                    .get_or_insert((self.items.functions[id].loc.file, error.range));
            }
        }
    }

    pub(super) fn was_freed(&self, token: u64) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|runtime| runtime.freed.contains(&token))
    }

    fn allocate_runtime(
        &mut self,
        value: Value,
        ty: Ty,
        align: u64,
        heap: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let value = self.byte_storage(value, ty, range)?;
        let origin = LocalOrigin {
            token: self.next_borrow,
            mutable: true,
        };
        self.next_borrow += 1;
        let version = self.bump_frame_epoch();
        self.frame_memory.insert(
            origin.token,
            FrameAllocation {
                ty,
                value,
                align: Some(align),
                version,
            },
        );
        if heap {
            self.runtime
                .as_mut()
                .expect("executing a program")
                .heap
                .insert(origin.token);
        }
        let mutable = flux_ty::Mutability::Mut;
        let pointer = Value::FramePointer {
            origin,
            ty,
            writable: true,
            write_bounds: None,
        };
        let target = ty.sequence_elem().unwrap_or(ty);
        Ok(pointer_view(
            pointer,
            Ty::raw_ptr(mutable, ty),
            Ty::raw_ptr(mutable, target),
        ))
    }

    fn runtime_malloc(
        &mut self,
        size: u64,
        align: u64,
        zeroed: bool,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if size > MAX_ELEMENTS {
            return Ok(Value::RawAddr(0));
        }
        let ty = Ty::array(Ty::int(IntTy::U8), size);
        let value = if zeroed {
            Value::ByteFill { ty, byte: 0 }
        } else {
            Value::Uninit(ty)
        };
        self.allocate_runtime(value, ty, align, true, range)
    }

    fn runtime_free(&mut self, pointer: &Value, range: TextRange) -> Result<(), EvalError> {
        if matches!(pointer, Value::RawAddr(0)) {
            return Ok(());
        }
        let ty = Ty::raw_ptr(flux_ty::Mutability::Mut, Ty::int(IntTy::U8));
        let (base, _, offset) = self.pointer_origin(pointer.clone(), ty, range)?;
        if matches!(base, Value::RawAddr(address) if address.wrapping_add(offset) == 0) {
            return Ok(());
        }
        let runtime = self.runtime.as_mut().expect("executing a program");
        if let Value::FramePointer { origin, .. } = base
            && offset == 0
            && runtime.heap.remove(&origin.token)
        {
            self.frame_memory.remove(&origin.token);
            runtime.freed.insert(origin.token);
            return Ok(());
        }
        Err(error(range, "invalid free".into()))
    }

    fn runtime_bytes(
        &mut self,
        pointer: &Value,
        count: u64,
        range: TextRange,
    ) -> Result<Vec<u8>, EvalError> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let ty = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(IntTy::U8));
        let (base, source, offset) = self.pointer_origin(pointer.clone(), ty, range)?;
        let ty = self.allocation_type(&base, source, range)?;
        if offset
            .checked_add(count)
            .is_none_or(|end| end > self.view_layout(ty, range).map_or(0, |layout| layout.size))
        {
            return Err(error(range, "out-of-bounds read".into()));
        }
        let storage = self.copy_source_storage(&base, source, range)?;
        let value = self.copy_bytes(&storage, ty, offset, count, range)?;
        let Value::Memory { bytes, .. } = value else {
            unreachable!("byte copy has byte storage")
        };
        bytes.read_concrete(range)
    }

    fn runtime_c_string(
        &mut self,
        pointer: &Value,
        range: TextRange,
    ) -> Result<Vec<u8>, EvalError> {
        let mut result = Vec::new();
        let ty = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(IntTy::U8));
        for offset in 0..MAX_ELEMENTS {
            let address = self.pointer_offset(pointer.clone(), ty, i128::from(offset), range)?;
            let [byte] = self.runtime_bytes(&address, 1, range)?[..] else {
                unreachable!("one byte requested")
            };
            if byte == 0 {
                return Ok(result);
            }
            result.push(byte);
        }
        Err(error(range, "unterminated string".into()))
    }

    fn stored_c_string(&mut self, input: Vec<u8>, range: TextRange) -> Result<Value, EvalError> {
        let value = c_string(input);
        let ty = Ty::array(
            Ty::int(IntTy::U8),
            value.array_len().expect("string is a byte array"),
        );
        self.allocate_runtime(value, ty, 1, false, range)
    }

    fn runtime_argv(&mut self, range: TextRange) -> Result<(Value, Value), EvalError> {
        let runtime = self.runtime.as_ref().expect("executing a program");
        if let Some(argv) = &runtime.argv {
            return Ok(argv.clone());
        }
        let args = runtime.args;
        let argc = self.allocate_runtime(
            integer(args.len() as u128, IntTy::I32),
            Ty::int(IntTy::I32),
            4,
            false,
            range,
        )?;
        let mut args_values = Vec::with_capacity(args.len() + 1);
        for arg in args {
            args_values.push(self.stored_c_string(arg.as_encoded_bytes().to_vec(), range)?);
        }
        args_values.push(Value::RawAddr(0));
        let mutable = flux_ty::Mutability::Mut;
        let pointer = Ty::raw_ptr(flux_ty::Mutability::Not, Ty::int(IntTy::U8));
        let array = Ty::array(pointer, args_values.len() as u64);
        let args_address =
            self.allocate_runtime(Value::Aggregate(args_values.into()), array, 8, false, range)?;
        let argv =
            self.allocate_runtime(args_address, Ty::raw_ptr(mutable, pointer), 8, false, range)?;
        self.runtime.as_mut().expect("executing a program").argv =
            Some((argc.clone(), argv.clone()));
        Ok((argc, argv))
    }

    fn errno_pointer(&mut self, range: TextRange) -> Result<Value, EvalError> {
        if let Some(pointer) = self
            .runtime
            .as_ref()
            .expect("executing a program")
            .errno
            .clone()
        {
            return Ok(pointer);
        }
        let pointer =
            self.allocate_runtime(integer(0, IntTy::I32), Ty::int(IntTy::I32), 4, false, range)?;
        self.runtime.as_mut().expect("executing a program").errno = Some(pointer.clone());
        Ok(pointer)
    }

    fn io_error(&mut self, code: i32, range: TextRange) -> Result<Value, EvalError> {
        let pointer = self.errno_pointer(range)?;
        let ty = Ty::raw_ptr(flux_ty::Mutability::Mut, Ty::int(IntTy::I32));
        self.frame_store(&pointer, ty, integer(code as u128, IntTy::I32), range)?;
        Ok(integer(u128::MAX, IntTy::Isize))
    }

    fn runtime_write_bytes(
        &mut self,
        destination: &Value,
        bytes: &[u8],
        range: TextRange,
    ) -> Result<(), EvalError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let ty = Ty::array(Ty::int(IntTy::U8), bytes.len() as u64);
        let value = Value::Memory {
            ty,
            bytes: Arc::new(Bytes::from_data(bytes)),
        };
        self.frame_store(
            destination,
            Ty::raw_ptr(flux_ty::Mutability::Mut, ty),
            value,
            range,
        )
    }

    pub(super) fn foreign(
        &mut self,
        id: FunctionId,
        args: Vec<Value>,
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let function = &self.items.functions[id];
        let name = function.link_name.unwrap_or(function.name);
        match (function.intrinsic, args.as_slice()) {
            (Some(flux_hir::Intrinsic::BlackBox), [value]) => return Ok(value.clone()),
            (Some(flux_hir::Intrinsic::SpinLoop), []) => return Ok(Value::unit()),
            _ => {}
        }
        if let Some((op, _, word)) = crate::mono::atomic_intrinsic(name.as_str()) {
            return self.runtime_atomic(op, word, &args, generics, range);
        }
        match (name.as_str(), args.as_slice()) {
            ("write", [fd, pointer, count]) => {
                let fd = bits(fd, range)?;
                if fd != 1 && fd != 2 {
                    return self.io_error(9, range);
                }
                let data = self.runtime_bytes(pointer, bits(count, range)? as u64, range)?;
                let output = &mut self.runtime.as_mut().expect("executing a program").output;
                let stream = if fd == 1 {
                    &mut output.stdout
                } else {
                    &mut output.stderr
                };
                stream.extend_from_slice(&data);
                Ok(integer(data.len() as u128, IntTy::Isize))
            }
            ("puts", [text]) => {
                let mut text = self.runtime_c_string(text, range)?;
                text.push(b'\n');
                self.runtime
                    .as_mut()
                    .expect("executing a program")
                    .output
                    .stdout
                    .extend(text);
                Ok(integer(0, IntTy::I32))
            }
            ("putchar", [value]) => {
                let byte = bits(value, range)? as u8;
                self.runtime
                    .as_mut()
                    .expect("executing a program")
                    .output
                    .stdout
                    .push(byte);
                Ok(integer(u128::from(byte), IntTy::I32))
            }
            ("printf", [format, arguments @ ..]) => {
                let data = self.format_foreign(format, arguments, range)?;
                let size = data.len();
                self.runtime
                    .as_mut()
                    .expect("executing a program")
                    .output
                    .stdout
                    .extend(data);
                Ok(integer(size as u128, IntTy::I32))
            }
            ("pthread_self", []) => Ok(integer(1, IntTy::Usize)),
            ("pthread_main_np", []) => Ok(integer(1, IntTy::I32)),
            ("pthread_key_create", [destination, _]) => {
                let &[pointer, _] = self.sigs[id].params.as_ref() else {
                    return Err(error(range, "invalid pthread key signature".into()));
                };
                let key_ty = pointer_pointee(pointer)
                    .and_then(Ty::as_int)
                    .ok_or_else(|| error(range, "invalid pthread key signature".into()))?;
                let key = self.runtime.as_ref().unwrap().thread_slots.len();
                self.frame_store(destination, pointer, integer(key as u128, key_ty), range)?;
                self.runtime
                    .as_mut()
                    .unwrap()
                    .thread_slots
                    .push(Some(Value::RawAddr(0)));
                Ok(integer(0, IntTy::I32))
            }
            ("pthread_getspecific", [key]) => {
                let key = bits(key, range)? as usize;
                let slots = &self.runtime.as_ref().unwrap().thread_slots;
                Ok(slots
                    .get(key)
                    .and_then(Clone::clone)
                    .unwrap_or(Value::RawAddr(0)))
            }
            ("pthread_setspecific", [key, value]) => {
                let key = bits(key, range)? as usize;
                let slots = &mut self.runtime.as_mut().unwrap().thread_slots;
                let Some(Some(slot)) = slots.get_mut(key) else {
                    return Ok(integer(22, IntTy::I32));
                };
                *slot = value.clone();
                Ok(integer(0, IntTy::I32))
            }
            ("pthread_key_delete", [key]) => {
                let key = bits(key, range)? as usize;
                let slots = &mut self.runtime.as_mut().unwrap().thread_slots;
                let status = if slots.get_mut(key).and_then(Option::take).is_some() {
                    0
                } else {
                    22
                };
                Ok(integer(status, IntTy::I32))
            }
            ("_tlv_atexit", [Value::Function(callback), argument]) => {
                self.runtime
                    .as_mut()
                    .unwrap()
                    .thread_exit
                    .push((*callback, argument.clone()));
                Ok(Value::unit())
            }
            ("pthread_threadid_np", [_, dest]) => {
                self.frame_store(
                    dest,
                    Ty::raw_ptr(flux_ty::Mutability::Mut, Ty::int(IntTy::U64)),
                    integer(1, IntTy::U64),
                    range,
                )?;
                Ok(integer(0, IntTy::I32))
            }
            ("getpid", []) => Ok(integer(u128::from(std::process::id()), IntTy::I32)),
            ("clock_gettime", [clock, destination]) => {
                let monotonic = if cfg!(target_os = "macos") { 8 } else { 1 };
                let nanos = match bits(clock, range)? {
                    0 => match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                        Ok(elapsed) => elapsed.as_nanos() as i128,
                        Err(before_epoch) => -(before_epoch.duration().as_nanos() as i128),
                    },
                    id if id == monotonic => {
                        self.runtime.as_ref().unwrap().start.elapsed().as_nanos() as i128
                    }
                    _ => {
                        self.io_error(22, range)?;
                        return Ok(integer(u128::MAX, IntTy::I32));
                    }
                };
                let seconds = nanos.div_euclid(1_000_000_000);
                let nanos = nanos.rem_euclid(1_000_000_000);
                let ty = Ty::array(Ty::int(IntTy::I64), 2);
                self.frame_store(
                    destination,
                    Ty::raw_ptr(flux_ty::Mutability::Mut, ty),
                    Value::Aggregate(
                        [
                            integer(seconds as u128, IntTy::I64),
                            integer(nanos as u128, IntTy::I64),
                        ]
                        .into(),
                    ),
                    range,
                )?;
                Ok(integer(0, IntTy::I32))
            }
            ("abs", [value]) => {
                // A C int can appear in MIR as one or more transparent wrappers.
                let sig = &self.sigs[id];
                let [param] = sig.params.as_ref() else {
                    return Err(error(range, "invalid abs signature".into()));
                };
                let int = Ty::int(IntTy::I32);
                let value = self.transmute(value.clone(), *param, int, range)?;
                let result = (bits(&value, range)? as i32)
                    .checked_abs()
                    .ok_or_else(|| error(range, "arithmetic precondition violated".into()))?;
                self.transmute(integer(result as u128, IntTy::I32), int, sig.ret, range)
            }
            ("strlen", [value]) => Ok(integer(
                self.runtime_c_string(value, range)?.len() as u128,
                IntTy::Usize,
            )),
            ("getentropy", [destination, count]) => {
                let count = bits(count, range)?;
                if count > 256 {
                    self.io_error(5, range)?;
                    return Ok(integer(u128::MAX, IntTy::I32));
                }
                let mut bytes = [0u8; 256];
                let bytes = &mut bytes[..count as usize];
                if let Err(error) = std::fs::File::open("/dev/urandom")
                    .and_then(|mut source| source.read_exact(bytes))
                {
                    self.io_error(error.raw_os_error().unwrap_or(5), range)?;
                    return Ok(integer(u128::MAX, IntTy::I32));
                }
                self.runtime_write_bytes(destination, bytes, range)?;
                Ok(integer(0, IntTy::I32))
            }
            ("getcwd", [output, size]) => {
                let mut directory = match std::env::current_dir() {
                    Ok(directory) => directory.as_os_str().as_encoded_bytes().to_vec(),
                    Err(error) => {
                        self.io_error(error.raw_os_error().unwrap_or(5), range)?;
                        return Ok(Value::RawAddr(0));
                    }
                };
                directory.push(0);
                let count = directory.len() as u64;
                if u128::from(count) > bits(size, range)? {
                    self.io_error(34, range)?;
                    return Ok(Value::RawAddr(0));
                }
                self.runtime_write_bytes(output, &directory, range)?;
                Ok(output.clone())
            }
            ("isatty", [_]) => Ok(integer(0, IntTy::I32)),
            ("read", [fd, destination, count]) => {
                if bits(fd, range)? != 0 {
                    return self.io_error(9, range);
                }
                let count = bits(count, range)?.min(u128::from(MAX_ELEMENTS)) as usize;
                let mut bytes = vec![0; count];
                let actual = match std::io::stdin().read(&mut bytes) {
                    Ok(actual) => actual,
                    Err(error) => return self.io_error(error.raw_os_error().unwrap_or(5), range),
                };
                self.runtime_write_bytes(destination, &bytes[..actual], range)?;
                Ok(integer(actual as u128, IntTy::Isize))
            }
            ("memcpy" | "memmove", [dst, src, count]) => {
                let operation = if name.as_str() == "memcpy" {
                    flux_hir::Intrinsic::CopyNonoverlapping
                } else {
                    flux_hir::Intrinsic::Copy
                };
                self.copy_storage(
                    src.clone(),
                    dst.clone(),
                    Ty::int(IntTy::U8),
                    bits(count, range)? as u64,
                    operation,
                    range,
                )?;
                Ok(dst.clone())
            }
            ("memset", [dst, value, count]) => {
                self.fill_storage(
                    dst.clone(),
                    Ty::int(IntTy::U8),
                    bits(count, range)? as u64,
                    bits(value, range)? as u8,
                    range,
                )?;
                Ok(dst.clone())
            }
            ("memcmp", [left, right, count]) => {
                let count = bits(count, range)? as u64;
                let left = self.runtime_bytes(left, count, range)?;
                let right = self.runtime_bytes(right, count, range)?;
                Ok(integer(left.cmp(&right) as i32 as u128, IntTy::I32))
            }
            ("malloc", [size]) => self.runtime_malloc(bits(size, range)? as u64, 16, false, range),
            ("calloc", [count, size]) => {
                let size = bits(count, range)?
                    .checked_mul(bits(size, range)?)
                    .and_then(|n| u64::try_from(n).ok());
                if let Some(size) = size {
                    self.runtime_malloc(size, 16, true, range)
                } else {
                    Ok(Value::RawAddr(0))
                }
            }
            ("posix_memalign", [place, align, size]) => {
                let align = bits(align, range)? as u64;
                if align < 8 || !align.is_power_of_two() {
                    return Ok(integer(22, IntTy::I32));
                }
                let pointer =
                    self.runtime_malloc(bits(size, range)? as u64, align, false, range)?;
                if matches!(pointer, Value::RawAddr(0)) {
                    return Ok(integer(12, IntTy::I32));
                }
                let mutable = flux_ty::Mutability::Mut;
                let storage = Ty::raw_ptr(mutable, Ty::int(IntTy::U8));
                self.frame_store(place, Ty::raw_ptr(mutable, storage), pointer, range)?;
                Ok(integer(0, IntTy::I32))
            }
            ("realloc", [pointer, size]) => {
                let size = bits(size, range)? as u64;
                let ty = Ty::int(IntTy::U8);
                let pointer_ty = Ty::raw_ptr(flux_ty::Mutability::Not, ty);
                let old_size = if matches!(pointer, Value::RawAddr(0)) {
                    None
                } else {
                    let (base, source, offset) =
                        self.pointer_origin(pointer.clone(), pointer_ty, range)?;
                    if matches!(base, Value::RawAddr(address) if address.wrapping_add(offset) == 0)
                    {
                        None
                    } else {
                        let valid = matches!(
                            base,
                            Value::FramePointer { origin, .. }
                                if offset == 0
                                    && self
                                        .runtime
                                        .as_ref()
                                        .expect("executing a program")
                                        .heap
                                        .contains(&origin.token)
                                    && self.frame_memory.contains_key(&origin.token)
                        );
                        if !valid {
                            return Err(error(range, "invalid realloc".into()));
                        }
                        let from = self.allocation_type(&base, source, range)?;
                        Some(self.view_layout(from, range)?.size)
                    }
                };
                let replacement = self.runtime_malloc(size, 16, false, range)?;
                if matches!(replacement, Value::RawAddr(0)) {
                    return Ok(replacement);
                }
                if let Some(old_size) = old_size {
                    let count = size.min(old_size);
                    self.copy_storage(
                        pointer.clone(),
                        replacement.clone(),
                        ty,
                        count,
                        flux_hir::Intrinsic::CopyNonoverlapping,
                        range,
                    )?;
                    self.runtime_free(pointer, range)?;
                }
                Ok(replacement)
            }
            ("free", [pointer]) => {
                self.runtime_free(pointer, range)?;
                Ok(Value::unit())
            }
            ("_NSGetArgc", []) => Ok(self.runtime_argv(range)?.0),
            ("_NSGetArgv", []) => Ok(self.runtime_argv(range)?.1),
            ("_NSGetEnviron", []) => {
                let mut entries: Vec<_> = self
                    .runtime
                    .as_ref()
                    .expect("executing a program")
                    .environment
                    .iter()
                    .map(|(key, value)| {
                        let mut entry = key.clone();
                        entry.push(b'=');
                        entry.extend_from_slice(value);
                        entry
                    })
                    .collect();
                entries.sort_unstable();
                let string = Ty::raw_ptr(flux_ty::Mutability::Mut, Ty::int(IntTy::U8));
                let mut pointers = Vec::with_capacity(entries.len() + 1);
                for entry in entries {
                    pointers.push(self.stored_c_string(entry, range)?);
                }
                pointers.push(Value::RawAddr(0));
                let array = Ty::array(string, pointers.len() as u64);
                let pointer = self.allocate_runtime(
                    Value::Aggregate(pointers.into()),
                    array,
                    8,
                    false,
                    range,
                )?;
                self.allocate_runtime(
                    pointer,
                    Ty::raw_ptr(flux_ty::Mutability::Mut, string),
                    8,
                    false,
                    range,
                )
            }
            ("getenv", [key]) => {
                let key = self.runtime_c_string(key, range)?;
                let value = self
                    .runtime
                    .as_ref()
                    .expect("executing a program")
                    .environment
                    .get(&key)
                    .cloned();
                match value {
                    Some(value) => self.stored_c_string(value, range),
                    None => Ok(Value::RawAddr(0)),
                }
            }
            ("setenv", [key, value, overwrite]) => {
                let key = self.runtime_c_string(key, range)?;
                let value = self.runtime_c_string(value, range)?;
                let env = &mut self
                    .runtime
                    .as_mut()
                    .expect("executing a program")
                    .environment;
                if bits(overwrite, range)? != 0 {
                    env.insert(key, value);
                } else {
                    env.entry(key).or_insert(value);
                }
                Ok(integer(0, IntTy::I32))
            }
            ("unsetenv", [key]) => {
                let key = self.runtime_c_string(key, range)?;
                self.runtime
                    .as_mut()
                    .expect("executing a program")
                    .environment
                    .remove(&key);
                Ok(integer(0, IntTy::I32))
            }
            ("__error" | "__errno_location", []) => self.errno_pointer(range),
            ("exit" | "_exit", [status]) => {
                self.runtime.as_mut().expect("executing a program").exit =
                    Some(bits(status, range)? as u8);
                Err(error(range, "program exited".into()))
            }
            ("abort", []) => {
                self.runtime.as_mut().expect("executing a program").exit = Some(134);
                Err(error(range, "program aborted".into()))
            }
            _ => Err(error(
                range,
                format!("foreign call `{name}` is unsupported"),
            )),
        }
    }

    fn format_foreign(
        &mut self,
        format: &Value,
        arguments: &[Value],
        range: TextRange,
    ) -> Result<Vec<u8>, EvalError> {
        let format = self.runtime_c_string(format, range)?;
        let mut chars = format.into_iter();
        let mut args = arguments.iter();
        let mut output = Vec::new();
        while let Some(byte) = chars.next() {
            if byte != b'%' {
                output.push(byte);
                continue;
            }
            let mut conversion = chars
                .next()
                .ok_or_else(|| error(range, "incomplete printf conversion".into()))?;
            if conversion == b'%' {
                output.push(b'%');
                continue;
            }
            let zero = conversion == b'0';
            let mut width = 0usize;
            while conversion.is_ascii_digit() {
                width = width
                    .saturating_mul(10)
                    .saturating_add(usize::from(conversion - b'0'));
                if width > MAX_ELEMENTS as usize {
                    return Err(error(range, "printf width is too large".into()));
                }
                conversion = chars
                    .next()
                    .ok_or_else(|| error(range, "incomplete printf conversion".into()))?;
            }
            while matches!(conversion, b'h' | b'l' | b'j' | b'z' | b't') {
                conversion = chars
                    .next()
                    .ok_or_else(|| error(range, "incomplete printf conversion".into()))?;
            }
            let value = args
                .next()
                .ok_or_else(|| error(range, "missing printf argument".into()))?;
            let text = match conversion {
                b's' => self.runtime_c_string(value, range)?,
                b'c' => vec![bits(value, range)? as u8],
                b'd' | b'i' => {
                    let Value::Int { bits, ty } = value else {
                        return Err(error(range, "printf expects an integer".into()));
                    };
                    sign_extend(*bits, *ty).to_string().into_bytes()
                }
                b'u' => bits(value, range)?.to_string().into_bytes(),
                b'x' => format!("{:x}", bits(value, range)?).into_bytes(),
                b'X' => format!("{:X}", bits(value, range)?).into_bytes(),
                b'o' => format!("{:o}", bits(value, range)?).into_bytes(),
                b'g' if let Value::Float {
                    bits,
                    ty: flux_ty::FloatTy::F64,
                } = value =>
                {
                    printf_general(f64::from_bits(*bits)).into_bytes()
                }
                _ => return Err(error(range, "unsupported printf conversion".into())),
            };
            output.resize(
                output.len() + width.saturating_sub(text.len()),
                if zero { b'0' } else { b' ' },
            );
            output.extend(text);
        }
        Ok(output)
    }

    fn runtime_atomic(
        &mut self,
        op: &str,
        word: AtomicWord,
        args: &[Value],
        generics: GenericArgs,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let expected = match op {
            "fence" => return Ok(Value::unit()),
            "load" => 1,
            "cas" => 3,
            _ => 2,
        };
        if args.len() != expected {
            return Err(error(range, "invalid atomic call signature".into()));
        }
        let mutable = flux_ty::Mutability::Mut;
        let ty = match word {
            AtomicWord::Usize => Ty::int(IntTy::Usize),
            AtomicWord::U8 => Ty::int(IntTy::U8),
            AtomicWord::U16 => Ty::int(IntTy::U16),
            AtomicWord::U32 => Ty::int(IntTy::U32),
            AtomicWord::Ptr => *generics
                .first()
                .ok_or_else(|| error(range, "missing atomic pointer type".into()))?,
        };
        let pointer_ty = Ty::raw_ptr(mutable, ty);
        let pointer = args
            .first()
            .ok_or_else(|| error(range, "missing atomic pointer".into()))?;
        let store =
            |this: &mut Self, value: Value| this.frame_store(pointer, pointer_ty, value, range);
        if op == "store" {
            store(self, args[1].clone())?;
            return Ok(Value::unit());
        }
        let old = self.pointer_value(pointer, pointer_ty, pointer_ty, range)?;
        match op {
            "load" => Ok(old),
            "cas" => {
                if self.runtime_equal(&old, &args[1], ty, range)? {
                    store(self, args[2].clone())?;
                }
                Ok(old)
            }
            "add" | "sub" => {
                let op = if op == "add" { BinOp::Add } else { BinOp::Sub };
                store(
                    self,
                    wrapping_binary(op, &old, &args[1]).map_err(|message| error(range, message))?,
                )?;
                Ok(old)
            }
            _ => Err(error(range, "unsupported atomic operation".into())),
        }
    }

    pub(super) fn runtime_address(
        &mut self,
        value: Value,
        ty: Ty,
        expose: bool,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        let (base, source, offset) = self.pointer_origin(value, ty, range)?;
        let key = match &base {
            Value::RawAddr(address) => return Ok(address.wrapping_add(offset)),
            Value::Static(id) => AddressKey::Static(self.runtime_linked_static(*id)),
            Value::FramePointer { origin, .. } => AddressKey::Frame(origin.token),
            Value::Ref(value) | Value::InteriorRef(value) => {
                AddressKey::Frozen(Arc::as_ptr(value) as usize)
            }
            Value::Function(instance) => AddressKey::Function(*instance),
            _ => return Err(error(range, "unable to resolve pointer address".into())),
        };
        let address = self.virtual_address(key, range)?;
        let runtime = self.runtime.as_mut().expect("executing a program");
        if expose || matches!(key, AddressKey::Frozen(_)) {
            match runtime.exposed.entry(address) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert((base, source));
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if let (
                        Value::FramePointer {
                            origin: existing_origin,
                            writable: existing_writable,
                            write_bounds: existing_bounds,
                            ..
                        },
                        Value::FramePointer {
                            origin: new_origin,
                            writable: true,
                            write_bounds: new_bounds,
                            ..
                        },
                    ) = (&mut entry.get_mut().0, &base)
                    {
                        existing_origin.mutable |= new_origin.mutable;
                        if !*existing_writable {
                            *existing_writable = true;
                            *existing_bounds = *new_bounds;
                        } else {
                            *existing_bounds = match (*existing_bounds, *new_bounds) {
                                (None, _) | (_, None) => None,
                                (Some((a, b)), Some((c, d))) => Some((a.min(c), b.max(d))),
                            };
                        }
                    }
                }
            }
        }
        Ok(address.wrapping_add(offset))
    }

    fn virtual_address(&mut self, key: AddressKey, range: TextRange) -> Result<u64, EvalError> {
        let runtime = self.runtime.as_mut().expect("executing a program");
        // Keep allocations at disjoint addresses and preserve every supported alignment.
        let next = (runtime.addresses.len() as u64 + 1)
            .checked_mul(1 << 32)
            .ok_or_else(|| error(range, "virtual address space exhausted".into()))?;
        Ok(*runtime.addresses.entry(key).or_insert(next))
    }

    pub(super) fn runtime_cell_cast(
        &mut self,
        value: &Value,
        from: Ty,
        target: Ty,
        range: TextRange,
    ) -> Result<Option<Value>, EvalError> {
        let (base, source, offset) = self.pointer_origin(value.clone(), from, range)?;
        let Value::FramePointer { mut origin, ty, .. } = base else {
            return Ok(None);
        };
        let pointee = pointer_pointee(target).ok_or_else(|| unsupported_view(range))?;
        let size = self.view_layout(pointee, range)?.size;
        if let Some(from_pointee) = pointer_pointee(from)
            && !self.direct_interior_cell(from_pointee)
            && !matches!(from_pointee.kind(), TyKind::Adt(adt, _) if flux_solve::is_lang_struct(self.items, adt.strukt, "ref_cell"))
        {
            let alloc_value = self
                .frame_memory
                .get(&origin.token)
                .map(|a| a.value.clone());
            if !self.within_interior_mutability(ty, alloc_value.as_ref(), offset, size, range)? {
                return Ok(None);
            }
        }
        origin.mutable = true;
        let base = Value::FramePointer {
            origin,
            ty,
            writable: true,
            write_bounds: Some((offset, offset.saturating_add(size))),
        };
        Ok(Some(Value::PointerOffset {
            pointer: Arc::new(base),
            source,
            offset,
            target,
            len: None,
        }))
    }

    pub(super) fn runtime_function_at(
        &self,
        address: u64,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        if let Some((value @ Value::Function(_), _)) = self
            .runtime
            .as_ref()
            .expect("executing a program")
            .exposed
            .get(&address)
        {
            return Ok(value.clone());
        }
        Err(error(range, "invalid function pointer".into()))
    }

    pub(super) fn runtime_from_address(&self, address: u64, target: Ty) -> Value {
        let runtime = self.runtime.as_ref().expect("executing a program");
        if let Some((&start, (pointer, source))) = runtime.exposed.range(..=address).next_back()
            && address - start <= MAX_ELEMENTS
        {
            return Value::PointerOffset {
                pointer: Arc::new(pointer.clone()),
                source: *source,
                offset: address - start,
                target,
                len: None,
            };
        }
        Value::RawAddr(address)
    }

    pub(super) fn runtime_pointer_cmp(
        &mut self,
        op: BinOp,
        left: Value,
        right: Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let key = |this: &mut Self, value: Value| -> Result<(u64, u64), EvalError> {
            let metadata = this.runtime_pointer_metadata(&value, ty, range)?;
            let address = this.runtime_address(value, ty, false, range)?;
            Ok((address, metadata))
        };
        let left = key(self, left)?;
        let right = key(self, right)?;
        let result = match op {
            BinOp::Eq => left == right,
            BinOp::Ne => left != right,
            BinOp::Lt => left < right,
            BinOp::Le => left <= right,
            BinOp::Gt => left > right,
            BinOp::Ge => left >= right,
            _ => return Err(error(range, "invalid pointer operation".into())),
        };
        Ok(Value::Bool(result))
    }

    pub(super) fn runtime_pointer_metadata(
        &mut self,
        value: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<u64, EvalError> {
        match pointer_pointee(ty).map(|pointee| self.sigs.metadata(pointee)) {
            Some(Metadata::Length) => self.slice_pointer_len(value, ty, range),
            Some(Metadata::VTable) => {
                let (object, concrete) = vtable_types(value, range)?;
                self.virtual_address(AddressKey::Vtable(object, concrete), range)
            }
            _ => Ok(0),
        }
    }

    pub(super) fn runtime_pointer_with_metadata(
        &mut self,
        data: Value,
        data_ty: Ty,
        metadata: &Value,
        target: Ty,
        range: TextRange,
    ) -> Result<Value, EvalError> {
        let TyKind::RawPtr(mutable, pointee) = target.kind() else {
            return Err(error(
                range,
                "pointer metadata requires a raw pointer".into(),
            ));
        };
        match self.sigs.metadata(pointee) {
            Metadata::Length => {
                let len = self.slice_pointer_len(metadata, target, range)?;
                let (pointer, source, offset) = self.pointer_origin(data, data_ty, range)?;
                Ok(Value::PointerOffset {
                    pointer: Arc::new(pointer),
                    source,
                    offset,
                    target,
                    len: Some(len),
                })
            }
            Metadata::VTable => {
                let (object, concrete) = vtable_types(metadata, range)?;
                Ok(Value::DynPointer {
                    pointer: Arc::new(pointer_view(data, data_ty, Ty::raw_ptr(mutable, concrete))),
                    concrete,
                    object,
                    mutable,
                })
            }
            _ => Ok(pointer_view(data, data_ty, target)),
        }
    }

    pub(super) fn runtime_equal(
        &mut self,
        l: &Value,
        r: &Value,
        ty: Ty,
        range: TextRange,
    ) -> Result<bool, EvalError> {
        if !ty.is_pointer() {
            return Ok(l == r);
        }
        let (left, _, left_offset) = self.pointer_origin(l.clone(), ty, range)?;
        let (right, _, right_offset) = self.pointer_origin(r.clone(), ty, range)?;
        let same = match (&left, &right) {
            (Value::RawAddr(l), Value::RawAddr(r)) => {
                return Ok(l.wrapping_add(left_offset) == r.wrapping_add(right_offset));
            }
            (Value::Static(l), Value::Static(r)) => {
                self.runtime_linked_static(*l) == self.runtime_linked_static(*r)
            }
            (Value::FramePointer { origin: l, .. }, Value::FramePointer { origin: r, .. }) => {
                l.token == r.token
            }
            (Value::Ref(l), Value::Ref(r)) | (Value::InteriorRef(l), Value::InteriorRef(r)) => {
                Arc::ptr_eq(l, r)
            }
            _ => false,
        };
        Ok(same && left_offset == right_offset)
    }
}

fn vtable_types(mut pointer: &Value, range: TextRange) -> Result<(Ty, Ty), EvalError> {
    while let Value::PointerView { pointer: inner, .. } = pointer {
        pointer = inner;
    }
    if let Value::DynPointer {
        object, concrete, ..
    } = pointer
    {
        Ok((*object, *concrete))
    } else {
        Err(error(range, "invalid vtable metadata".into()))
    }
}

fn integer(bits: u128, ty: IntTy) -> Value {
    Value::Int {
        bits: truncate(bits, ty),
        ty,
    }
}

fn bits(value: &Value, range: TextRange) -> Result<u128, EvalError> {
    match value {
        Value::Int { bits, .. } => Ok(*bits),
        _ => Err(error(range, "foreign call expects an integer".into())),
    }
}

fn printf_general(value: f64) -> String {
    if value.is_nan() {
        return if value.is_sign_negative() {
            "-nan"
        } else {
            "nan"
        }
        .into();
    }
    if value.is_infinite() {
        return value.to_string();
    }
    fn trim_fraction(text: &str) -> &str {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.')
        } else {
            text
        }
    }

    // Default %g keeps six significant digits and selects notation after rounding.
    let scientific = format!("{value:.5e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("finite scientific notation");
    let exponent: i32 = exponent.parse().expect("decimal exponent");
    if (-4..6).contains(&exponent) {
        let decimals = (5 - exponent) as usize;
        trim_fraction(&format!("{value:.decimals$}")).to_owned()
    } else {
        format!("{}e{exponent:+03}", trim_fraction(mantissa))
    }
}

fn c_string(bytes: Vec<u8>) -> Value {
    Value::Aggregate(
        bytes
            .into_iter()
            .chain([0])
            .map(|byte| integer(u128::from(byte), IntTy::U8))
            .collect(),
    )
}
