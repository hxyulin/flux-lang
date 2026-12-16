//! Exceptional call edges and typed forwarding for Keel's direct-only invoke.
use super::{Ctx, Lower, Values, aligned, content_symbol};
use flux_mir::{Body, TerminatorKind, UnwindAction};
use keel_frontend::FunctionBuilder;
use keel_ir::{
    AbiParam, BlockCall, Clause, FuncDecl, FuncRef, Function, FunctionAttrs, Inst, InstData,
    Module, SigRef, Signature, Type, Value,
};

pub(crate) const PERSONALITY: &str = "__flux_eh_personality";

pub(super) enum Call {
    Direct {
        callee: FuncRef,
        location: Option<Value>,
    },
    Indirect {
        sig: SigRef,
        pointer: Value,
    },
}

pub(super) fn declare_personality(module: &mut Module) {
    let functions = &module.functions;
    let resume = functions
        .iter()
        .any(|f| f.callees().any(|(_, c)| c.name == RESUME));
    let personality = functions
        .iter()
        .any(|f| f.personality.as_deref() == Some(PERSONALITY));
    for (used, name) in [(resume, RESUME), (personality, PERSONALITY)] {
        if used
            && module.signature(name).is_none()
            && let Some(decl) = runtime_decl(name)
        {
            module.decls.push(decl);
        }
    }
}

const RESUME: &str = "_Unwind_Resume";

/// The declaration of a function of the unwinding runtime, which lowered
/// code refers to without an item that declares it.
pub(super) fn runtime_decl(name: &str) -> Option<FuncDecl> {
    match name {
        RESUME => Some(FuncDecl {
            name: RESUME.into(),
            sig: Signature::new(&[Type::Ptr], &[]),
            attrs: FunctionAttrs {
                noreturn: true,
                ..FunctionAttrs::default()
            },
        }),
        PERSONALITY => Some(FuncDecl {
            name: PERSONALITY.into(),
            sig: Signature::new(
                &[Type::I32, Type::I32, Type::I64, Type::Ptr, Type::Ptr],
                &[Type::I32],
            ),
            attrs: FunctionAttrs {
                nounwind: true,
                ..FunctionAttrs::default()
            },
        }),
        _ => None,
    }
}

/// Process-root calls share a catch-all pad with no borrowed SSA locals.
pub(super) fn entry_call(
    b: &mut FunctionBuilder<'_>,
    callee: FuncRef,
    args: &[Value],
    landing: Option<keel_ir::Block>,
) -> Inst {
    let Some(landing) = landing else {
        return b.ins().call(callee, args);
    };
    let normal = b.create_block();
    let call = b.ins().build(InstData::Invoke {
        func: callee,
        args: keel_ir::CallArgs::from(args.to_vec()),
        dests: Box::new([
            BlockCall {
                block: normal,
                args: vec![],
            },
            BlockCall {
                block: landing,
                args: vec![],
            },
        ]),
    });
    b.switch_to_block(normal);
    call
}

impl Ctx<'_> {
    fn indirect_thunk(&mut self, original: &Signature, extra_args: &[Type]) -> (String, Signature) {
        let mut signature = original.clone();
        signature.variadic = false;
        for &ty in extra_args {
            signature.params.push(AbiParam::new(ty));
        }
        // Preserve the position and purpose of an existing sret parameter.
        signature.params.push(AbiParam::new(Type::Ptr));
        let key = (original.clone(), extra_args.to_vec());
        if let Some(name) = self.indirect_thunks.get(&key) {
            return (name.clone(), signature);
        }
        let name = content_symbol(
            "unwind_indirect",
            format!("{original:?}:{extra_args:?}").as_bytes(),
        );
        let mut function = Function::new(&name, signature.clone());
        function.local = true;
        // Inlining an indirect call into an invoke would need indirect-invoke
        // IR support. Keep this forwarding frame and its unwind table intact.
        function.attrs.noinline = true;
        let mut b = FunctionBuilder::new(&mut function);
        let entry = b.create_block();
        b.switch_to_block(entry);
        let mut args: Vec<_> = original
            .params
            .iter()
            .map(|p| b.append_block_param(entry, p.ty))
            .collect();
        for &ty in extra_args {
            args.push(b.append_block_param(entry, ty));
        }
        let pointer = b.append_block_param(entry, Type::Ptr);
        let sig = b.import_signature(original.clone());
        let call = b.ins().call_indirect(sig, pointer, &args);
        let results = b.function().inst_results(call).to_vec();
        b.ins().return_(&results);
        b.seal_all_blocks();
        b.finalize();
        self.generated_functions.push(function);
        self.indirect_thunks.insert(key, name.clone());
        (name, signature)
    }
}

impl Lower<'_, '_, '_> {
    pub(super) fn catch_unwind(
        &mut self,
        args: &[flux_mir::Operand],
        dest: &flux_mir::Place,
        target: Option<flux_mir::BasicBlock>,
    ) {
        let pointer = self.scalar(&args[0]).expect("panic callback pointer");
        let data = self.scalar(&args[1]).expect("panic callback data");
        if self.ctx.panic_strategy == flux_mir::PanicStrategy::Abort {
            let sig = self.b.import_signature(Signature::new(&[Type::Ptr], &[]));
            self.b.ins().call_indirect(sig, pointer, &[data]);
            let zero = self.b.ins().iconst(Type::I64, 0);
            let null = self
                .b
                .ins()
                .convert(keel_ir::ConvertOp::IntToPtr, Type::Ptr, zero);
            self.write(dest, &[null]);
        } else {
            self.b.function_mut().personality = Some(PERSONALITY.into());
            let (name, signature) = self
                .ctx
                .indirect_thunk(&Signature::new(&[Type::Ptr], &[]), &[]);
            let callee = self.b.import_function(&name, signature);
            let normal = self.b.create_block();
            let handler = self.b.create_block();
            let done = self.b.create_block();
            let exception = self.b.append_block_param(done, Type::Ptr);
            self.b.ins().build(InstData::Invoke {
                func: callee,
                args: keel_ir::CallArgs::from(vec![data, pointer]),
                dests: Box::new([
                    BlockCall {
                        block: normal,
                        args: vec![],
                    },
                    BlockCall {
                        block: handler,
                        args: vec![],
                    },
                ]),
            });
            self.b.switch_to_block(normal);
            let zero = self.b.ins().iconst(Type::I64, 0);
            let null = self
                .b
                .ins()
                .convert(keel_ir::ConvertOp::IntToPtr, Type::Ptr, zero);
            self.b.ins().jump(done, &[null]);
            self.b.switch_to_block(handler);
            let pad = self.b.ins().build(InstData::LandingPad {
                clauses: vec![Clause::Catch(None)],
            });
            let caught = self.b.function().inst_results(pad)[0];
            self.b.ins().jump(done, &[caught]);
            self.b.switch_to_block(done);
            self.write(dest, &[exception]);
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

    /// Emits a call and leaves the builder in its normal continuation.
    pub(super) fn emit_call(&mut self, call: Call, values: &[Value]) -> Inst {
        let action = self.unwind_action;
        if !matches!(action, UnwindAction::Cleanup(_) | UnwindAction::Terminate) {
            return match call {
                Call::Direct {
                    callee,
                    location: None,
                } => self.b.ins().call(callee, values),
                Call::Direct {
                    callee,
                    location: Some(location),
                } => {
                    let mut arguments = values.to_vec();
                    arguments.push(location);
                    self.b.ins().call(callee, &arguments)
                }
                Call::Indirect { sig, pointer } => self.b.ins().call_indirect(sig, pointer, values),
            };
        }
        let mut arguments: Values = values.iter().copied().collect();
        let callee = match call {
            Call::Direct { callee, location } => {
                arguments.extend(location);
                callee
            }
            Call::Indirect { sig, pointer } => {
                let original = self.b.function().signature(sig).clone();
                let extra_args: Vec<Type> = if original.variadic {
                    values[original.params.len()..]
                        .iter()
                        .map(|&v| self.b.function().value_type(v))
                        .collect()
                } else {
                    Vec::new()
                };
                let (name, signature) = self.ctx.indirect_thunk(&original, &extra_args);
                arguments.push(pointer);
                self.b.import_function(&name, signature)
            }
        };
        let catch_all = match action {
            UnwindAction::Cleanup(target) => {
                let propagates = self
                    .cleanup_propagates
                    .get_or_insert_with(|| propagating_blocks(self.body));
                !propagates[target.index()]
            }
            UnwindAction::Terminate => true,
            UnwindAction::Unreachable | UnwindAction::Continue => {
                return self.b.ins().call(callee, &arguments);
            }
        };
        // Invokes with the same cleanup share one landing pad. A value that
        // differs between them reaches it as an argument on the unwind edge.
        let key = match action {
            UnwindAction::Cleanup(target) => (Some(target), catch_all),
            _ => (None, catch_all),
        };
        let normal = self.b.create_block();
        let shared = self.landing_blocks.get(&key).copied();
        let landing = shared.unwrap_or_else(|| self.b.create_block());
        let call = self.b.ins().build(InstData::Invoke {
            func: callee,
            args: keel_ir::CallArgs::from(arguments.to_vec()),
            dests: Box::new([
                BlockCall {
                    block: normal,
                    args: vec![],
                },
                BlockCall {
                    block: landing,
                    args: vec![],
                },
            ]),
        });
        if shared.is_none() {
            self.landing_blocks.insert(key, landing);
            self.b.switch_to_block(landing);
            let pad = self.b.ins().build(InstData::LandingPad {
                clauses: vec![if catch_all {
                    Clause::Catch(None)
                } else {
                    Clause::Cleanup
                }],
            });
            let exception = self.b.function().inst_results(pad)[0];
            let slot = self
                .exception_slot
                .expect("exceptional body has an exception slot");
            self.b
                .ins()
                .store_with_flags(exception, slot, aligned(Type::Ptr));
            match action {
                UnwindAction::Cleanup(target) => {
                    self.b.ins().jump(self.blocks[target.index()], &[]);
                }
                UnwindAction::Terminate => self.abort_unwind(),
                _ => unreachable!("only cleanup and terminate create landing pads"),
            }
        }
        self.b.switch_to_block(normal);
        call
    }

    pub(super) fn resume_unwind(&mut self) {
        let slot = self.exception_slot.expect("resume has an exception slot");
        let exception = self
            .b
            .ins()
            .load_with_flags(Type::Ptr, slot, aligned(Type::Ptr));
        let resume = self
            .b
            .import_function("_Unwind_Resume", Signature::new(&[Type::Ptr], &[]));
        self.b.ins().call(resume, &[exception]);
        self.b.ins().trap();
    }

    pub(super) fn abort_unwind(&mut self) {
        let abort = self.panic_block();
        self.b.ins().jump(abort, &[]);
    }
}

/// What a body's cleanup needs from its frame.
pub(super) struct Cleanups {
    /// Cleanup blocks that resume without doing anything a caller can
    /// observe. A call that unwinds into one needs no landing pad.
    resumes_only: Vec<bool>,
    /// Blocks still reachable when no call enters such a block.
    live: Vec<bool>,
}

impl Cleanups {
    /// `None` for a body in which no call has a cleanup block.
    pub(super) fn of(body: &Body) -> Option<Cleanups> {
        Self::with_drops(body, &|_| false)
    }

    /// [`Cleanups::of`] for a body whose drops are not expanded yet, where
    /// `no_glue` says that a block's drop will expand to nothing.
    fn with_drops(body: &Body, no_glue: &dyn Fn(flux_mir::BasicBlock) -> bool) -> Option<Cleanups> {
        body.blocks
            .values()
            .any(|data| matches!(data.terminator.unwind, UnwindAction::Cleanup(_)))
            .then(|| {
                let resumes_only = resuming_blocks(body, no_glue);
                let live = live_blocks(body, &resumes_only, no_glue);
                Cleanups { resumes_only, live }
            })
    }

    /// The exceptional exit to lower for `block`'s terminator.
    pub(super) fn action(&self, body: &Body, block: flux_mir::BasicBlock) -> UnwindAction {
        match body.blocks[block].terminator.unwind {
            UnwindAction::Cleanup(target) if self.resumes_only[target.index()] => {
                UnwindAction::Continue
            }
            action => action,
        }
    }

    pub(super) fn is_live(&self, block: flux_mir::BasicBlock) -> bool {
        self.live[block.index()]
    }

    /// Whether a live terminator stores the exception it lands with.
    pub(super) fn lands(&self, body: &Body) -> bool {
        body.blocks.iter().any(|(block, _)| {
            self.is_live(block)
                && matches!(
                    self.action(body, block),
                    UnwindAction::Cleanup(_) | UnwindAction::Terminate
                )
        })
    }
}

/// The blocks of a body that lowers without a landing pad.
pub(super) struct Straight(Option<Vec<bool>>);

impl Straight {
    /// Whether the lowered function keeps `block`. Cleanup blocks that only
    /// resume are never entered.
    pub(super) fn keeps(&self, block: flux_mir::BasicBlock) -> bool {
        self.0.as_ref().is_none_or(|live| live[block.index()])
    }
}

/// The live blocks of the instance of `body` with `args` if it lowers
/// without a landing pad: every call that can unwind leaves the exception
/// to the caller. `body` is the function's own MIR, before its generic
/// arguments are substituted and its drops expanded, so the test costs no
/// instantiation. A drop of a value with drop glue fails it, because the
/// glue may clean up between fields.
pub(super) fn passes_unwinds_on(
    items: &flux_hir::ItemTree,
    sigs: &flux_ty::Signatures,
    body: &Body,
    args: &[flux_ty::Ty],
) -> Option<Straight> {
    if !body.has_unwind() {
        return Some(Straight(None));
    }
    let no_glue = |block: flux_mir::BasicBlock| match &body.blocks[block].terminator.kind {
        TerminatorKind::Drop { place, .. } => {
            let ty = body.place_ty(place, sigs).subst(args);
            !flux_solve::traits::needs_drop(items, sigs, &[], ty)
        }
        _ => false,
    };
    let cleanups = Cleanups::with_drops(body, &no_glue);
    body.blocks
        .iter()
        .all(|(block, data)| {
            let (live, action) = match &cleanups {
                Some(cleanups) => (cleanups.is_live(block), cleanups.action(body, block)),
                None => (true, data.terminator.unwind),
            };
            !live
                || match data.terminator.kind {
                    TerminatorKind::UnwindResume | TerminatorKind::UnwindTerminate => false,
                    TerminatorKind::Drop { .. } => no_glue(block),
                    _ => matches!(action, UnwindAction::Unreachable | UnwindAction::Continue),
                }
        })
        .then(|| Straight(cleanups.map(|cleanups| cleanups.live)))
}

/// A statement whose effect ends with the frame: it writes a local.
fn dies_with_frame(statement: &flux_mir::Statement) -> bool {
    match &statement.kind {
        flux_mir::StatementKind::Assign(dest, rvalue) => {
            !matches!(rvalue, flux_mir::Rvalue::InlineAsm { .. })
                && !dest.projection.iter().any(|elem| {
                    matches!(
                        elem,
                        flux_mir::ProjectionElem::Deref | flux_mir::ProjectionElem::BoxDeref
                    )
                })
        }
        flux_mir::StatementKind::StorageDead(_) | flux_mir::StatementKind::PlaceMention(_) => true,
    }
}

/// The successors that `block` can reach without unwinding, where a drop
/// without glue only continues.
fn normal_successors<'a>(
    body: &'a Body,
    block: flux_mir::BasicBlock,
) -> impl Iterator<Item = flux_mir::BasicBlock> + 'a {
    body.blocks[block].terminator.kind.successors()
}

/// The blocks from which every path resumes, and runs nothing but branches
/// and writes to locals on the way. Generic cleanup is like this once its
/// drops turn out to have no glue. A cycle is excluded: it might not end.
fn resuming_blocks(body: &Body, no_glue: &dyn Fn(flux_mir::BasicBlock) -> bool) -> Vec<bool> {
    let count = body.blocks.len();
    let mut resumes = vec![false; count];
    // How many of a block's edges lead to a block not yet known to resume.
    let mut waiting = vec![usize::MAX; count];
    let mut predecessors: Vec<Vec<u32>> = vec![Vec::new(); count];
    let mut pending = Vec::new();
    for (block, data) in body.blocks.iter() {
        if !data.statements.iter().all(dies_with_frame) {
            continue;
        }
        match &data.terminator.kind {
            TerminatorKind::UnwindResume => {
                resumes[block.index()] = true;
                pending.push(block.index());
            }
            TerminatorKind::Goto(_) | TerminatorKind::SwitchInt { .. } => {}
            TerminatorKind::Drop { .. } if no_glue(block) => {}
            _ => continue,
        }
        if !resumes[block.index()] {
            waiting[block.index()] = 0;
            for target in normal_successors(body, block) {
                waiting[block.index()] += 1;
                predecessors[target.index()].push(block.index() as u32);
            }
        }
    }
    while let Some(block) = pending.pop() {
        for &predecessor in &predecessors[block] {
            let predecessor = predecessor as usize;
            waiting[predecessor] -= 1;
            if waiting[predecessor] == 0 {
                resumes[predecessor] = true;
                pending.push(predecessor);
            }
        }
    }
    resumes
}

fn live_blocks(
    body: &Body,
    resumes_only: &[bool],
    no_glue: &dyn Fn(flux_mir::BasicBlock) -> bool,
) -> Vec<bool> {
    let mut live = vec![false; body.blocks.len()];
    let mut pending = vec![Body::entry()];
    while let Some(block) = pending.pop() {
        if std::mem::replace(&mut live[block.index()], true) {
            continue;
        }
        pending.extend(normal_successors(body, block));
        if let UnwindAction::Cleanup(target) = body.blocks[block].terminator.unwind
            && !resumes_only[target.index()]
            && !no_glue(block)
        {
            pending.push(target);
        }
    }
    live
}

/// Mark blocks that can reach a propagating exit. A terminating cleanup claims
/// the exception during phase one, even when no outer handler exists.
fn propagating_blocks(body: &Body) -> Vec<bool> {
    // Build flat predecessor lists once per function, rather than scanning
    // overlapping lexical cleanup ladders for every exceptional call.
    let mut offsets = vec![0usize; body.blocks.len() + 1];
    let mut propagates = vec![false; body.blocks.len()];
    let mut pending = Vec::new();
    for (block, data) in body.blocks.iter() {
        let term = &data.terminator;
        if matches!(term.kind, TerminatorKind::UnwindResume)
            || term.unwind == UnwindAction::Continue
        {
            propagates[block.index()] = true;
            pending.push(block.index());
        }
        for target in term.successors() {
            offsets[target.index() + 1] += 1;
        }
    }
    for index in 1..offsets.len() {
        offsets[index] += offsets[index - 1];
    }
    let mut predecessors = vec![0usize; offsets[body.blocks.len()]];
    let mut cursor = offsets.clone();
    for (block, data) in body.blocks.iter() {
        for target in data.terminator.successors() {
            let index = target.index();
            predecessors[cursor[index]] = block.index();
            cursor[index] += 1;
        }
    }
    while let Some(block) = pending.pop() {
        for &predecessor in &predecessors[offsets[block]..offsets[block + 1]] {
            if !std::mem::replace(&mut propagates[predecessor], true) {
                pending.push(predecessor);
            }
        }
    }
    propagates
}
