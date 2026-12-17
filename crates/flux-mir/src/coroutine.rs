//! Stable coroutine frames, resumption states and checked cancellation paths.
use crate::{
    AggregateKind, AssertMessage, BasicBlock, BasicBlockData, Body, Constant, FileMir, Local,
    LocalDecl, LocalKind, Operand, Place, ProjectionElem, Rvalue, Statement, StatementKind,
    Terminator, TerminatorKind, UnwindAction,
};
use flux_hir::{Hir, Intrinsic, ItemTree};
use flux_intern::Symbol;
use flux_ty::{ClosureArgs, ClosureKind, Instance, IntTy, Mutability, Signatures, Ty, TyKind};

// Suspension indices start at one; these states have no remaining scoped values.
const COMPLETE: u64 = u64::MAX;
const POISONED: u64 = u64::MAX - 1;

fn lang(items: &ItemTree, name: &str) -> flux_hir::FunctionId {
    items.lang_fns[&Symbol::intern(name)]
}
fn local(body: &mut Body, ty: Ty, kind: LocalKind) -> Local {
    body.locals.alloc(LocalDecl { ty, kind })
}
fn block(body: &mut Body, statements: Vec<Statement>, kind: TerminatorKind) -> BasicBlock {
    body.blocks.alloc(BasicBlockData {
        statements,
        terminator: Terminator {
            unwind: crate::UnwindAction::Unreachable,
            kind,
            range: Default::default(),
        },
    })
}
fn assign(place: Place, value: Rvalue) -> Statement {
    Statement {
        kind: StatementKind::Assign(place, value),
        range: Default::default(),
    }
}
fn number(value: u64) -> Operand {
    Operand::Const(Constant::int(value as i128, IntTy::Usize))
}
fn frame_field_place(pointer: Local, field: u32) -> Place {
    Place::from(pointer).deref().field(field)
}
fn state(pointer: Local) -> Place {
    Place::from(pointer).deref().field(0)
}
fn go(target: BasicBlock) -> TerminatorKind {
    TerminatorKind::Goto(target)
}

struct Source {
    body: Body,
    frame: Ty,
    /// For each source local, its field index in `frame` if it must live across
    /// suspension points (or is borrowed / a parameter / return slot); `None`
    /// keeps the local on the stack.
    frame_fields: Vec<Option<u32>>,
    awaits: Vec<(BasicBlock, BasicBlock)>,
    panic_strategy: crate::PanicStrategy,
}
fn source(hir: &Hir, sigs: &Signatures, mir: &FileMir, capture: Ty) -> Source {
    let TyKind::Closure(id, args) = capture.kind() else {
        panic!("coroutine capture is a closure");
    };
    let template = mir
        .closure_body(id, ClosureKind::FnOnce)
        .expect("coroutine capture has a body");
    let body = crate::mono::subst_body(hir, sigs, template, ClosureArgs::split(args).parent);
    let awaits: Vec<(BasicBlock, BasicBlock)> = body
        .blocks
        .iter()
        .filter_map(|(id, data)| {
            let TerminatorKind::Call {
                func,
                target: Some(target),
                ..
            } = &data.terminator.kind
            else {
                return None;
            };
            if hir.items.functions[*func].intrinsic != Some(Intrinsic::CoroutineAwait) {
                return None;
            }
            let TerminatorKind::SwitchInt {
                discr: Operand::Const(Constant::Bool(false)),
                targets,
                ..
            } = &body.blocks[*target].terminator.kind
            else {
                panic!("await retains its cleanup fork");
            };
            assert_eq!(targets.len(), 1, "one await cleanup arm");
            Some((id, targets[0].1))
        })
        .collect();
    let mut in_frame = vec![false; body.locals.len()];
    if !in_frame.is_empty() {
        let end = body.param_count.min(in_frame.len() - 1);
        in_frame[..=end].fill(true);
    }
    if !awaits.is_empty() {
        for data in body.blocks.values() {
            for statement in &data.statements {
                if let StatementKind::Assign(_, Rvalue::Ref { place, .. }) = &statement.kind {
                    in_frame[place.local.index()] = true;
                }
            }
        }
        let all_tracked = vec![true; body.locals.len()];
        let live_out = crate::borrowck::liveness_where(&body, &all_tracked, true, None);
        for &(await_block, _) in &awaits {
            for &local in &live_out[await_block.index()] {
                in_frame[local as usize] = true;
            }
            if let TerminatorKind::Call { args, .. } = &body.blocks[await_block].terminator.kind {
                for op in args {
                    if let Operand::Copy(place) | Operand::Move(place) = op {
                        in_frame[place.local.index()] = true;
                        for index in place.index_locals() {
                            in_frame[index.index()] = true;
                        }
                    }
                }
            }
        }
    }
    let mut fields = vec![Ty::int(IntTy::Usize)];
    let mut frame_fields = vec![None; body.locals.len()];
    for (index, decl) in body.locals.values().enumerate() {
        if in_frame[index] {
            frame_fields[index] = Some(fields.len() as u32);
            fields.push(decl.ty);
        }
    }
    Source {
        panic_strategy: mir.panic_strategy,
        body,
        frame: Ty::tuple(&fields),
        frame_fields,
        awaits,
    }
}

pub(crate) fn body_of(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    instance: Instance,
) -> Option<Body> {
    let operation = hir.items.functions[instance.function].intrinsic?;
    if !matches!(
        operation,
        Intrinsic::CoroutineNew | Intrinsic::CoroutinePoll | Intrinsic::CoroutineDrop
    ) {
        return None;
    }
    let capture = instance.args[0];
    let source = source(hir, sigs, mir, capture);
    Some(if operation == Intrinsic::CoroutineNew {
        construct(hir, sigs, mir, instance, &source)
    } else {
        resume(
            hir,
            sigs,
            instance,
            &source,
            operation == Intrinsic::CoroutineDrop,
        )
    })
}

fn construct(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    instance: Instance,
    source: &Source,
) -> Body {
    let signature =
        flux_solve::traits::instance_sig(&hir.items, sigs, instance.function, instance.args);
    let mut body = Body::empty(Some(instance.function));
    let ret = local(&mut body, signature.ret, LocalKind::Return);
    let capture = local(&mut body, instance.args[0], LocalKind::Param);
    body.param_count = 1;
    let raw = local(
        &mut body,
        Ty::raw_ptr(Mutability::Mut, Ty::int(IntTy::U8)),
        LocalKind::Temp,
    );
    let pointer = local(
        &mut body,
        Ty::raw_ptr(Mutability::Mut, source.frame),
        LocalKind::Temp,
    );
    let layout = crate::layout::Layouts::new(&hir.items, sigs, &mir.discriminants).of(source.frame);
    block(
        &mut body,
        vec![],
        TerminatorKind::Call {
            func: lang(&hir.items, "coroutine_alloc"),
            generic_args: &[],
            args: vec![number(layout.size), number(layout.align)],
            dest: raw.into(),
            target: Some(BasicBlock::from_raw(1)),
        },
    );
    let TyKind::Adt(coroutine, args) = signature.ret.kind() else {
        unreachable!();
    };
    let marker_ty = flux_solve::field_types(sigs, coroutine.strukt, args)[1];
    let marker = local(&mut body, marker_ty, LocalKind::Temp);
    let TyKind::Adt(marker_def, _) = marker_ty.kind() else {
        unreachable!();
    };
    let mut statements = vec![
        assign(
            pointer.into(),
            Rvalue::Cast(Operand::Copy(raw.into()), body.locals[pointer].ty),
        ),
        assign(state(pointer), Rvalue::Use(number(0))),
        assign(
            frame_field_place(
                pointer,
                source.frame_fields[1].expect("capture param lives in frame"),
            ),
            Rvalue::Use(Operand::Move(capture.into())),
        ),
        assign(
            frame_field_place(
                pointer,
                source.frame_fields[2].expect("unit arg lives in frame"),
            ),
            Rvalue::Use(Operand::Const(Constant::Unit)),
        ),
        assign(
            marker.into(),
            Rvalue::Aggregate(AggregateKind::Struct(marker_def.strukt), vec![]),
        ),
    ];
    let pinned_ty = flux_solve::field_types(sigs, coroutine.strukt, args)[2];
    let pinned = local(&mut body, pinned_ty, LocalKind::Temp);
    let TyKind::Adt(pinned_def, _) = pinned_ty.kind() else {
        unreachable!();
    };
    statements.push(assign(
        pinned.into(),
        Rvalue::Aggregate(AggregateKind::Struct(pinned_def.strukt), vec![]),
    ));
    statements.push(assign(
        ret.into(),
        Rvalue::Aggregate(
            AggregateKind::Struct(coroutine.strukt),
            vec![
                Operand::Copy(raw.into()),
                Operand::Move(marker.into()),
                Operand::Move(pinned.into()),
            ],
        ),
    ));
    block(&mut body, statements, TerminatorKind::Return);
    body
}

/// Rebase suspension-crossing places into the stable allocation while keeping
/// non-crossing locals on the stack. Index projections still name MIR locals,
/// so snapshot frame-backed index fields immediately before use.
struct Rebase<'a> {
    pointer: Local,
    frame_fields: &'a [Option<u32>],
    indices: Vec<Local>,
}
impl Rebase<'_> {
    fn place(&self, place: &mut Place, statements: &mut Vec<Statement>) {
        let mut projection = if let Some(field) = self.frame_fields[place.local.index()] {
            place.local = self.pointer;
            vec![ProjectionElem::Deref, ProjectionElem::Field(field)]
        } else {
            place.local = self.indices[place.local.index()];
            Vec::with_capacity(place.projection.len())
        };
        for &element in place.projection.iter() {
            projection.push(if let ProjectionElem::Index(index) = element {
                let scratch = self.indices[index.index()];
                if let Some(field) = self.frame_fields[index.index()] {
                    statements.push(assign(
                        scratch.into(),
                        Rvalue::Use(Operand::Copy(frame_field_place(self.pointer, field))),
                    ));
                }
                ProjectionElem::Index(scratch)
            } else {
                element
            });
        }
        place.projection = projection.into_iter().collect();
    }
    fn operand(&self, operand: &mut Operand, statements: &mut Vec<Statement>) {
        if let Operand::Move(place) | Operand::Copy(place) = operand {
            self.place(place, statements);
        }
    }
    fn value(&self, value: &mut Rvalue, statements: &mut Vec<Statement>) {
        match value {
            Rvalue::Use(op)
            | Rvalue::UnaryOp(_, op)
            | Rvalue::Cast(op, _)
            | Rvalue::Repeat(op, _)
            | Rvalue::Unsize(op, _) => self.operand(op, statements),
            Rvalue::WithAddr(a, b) | Rvalue::BinaryOp(_, a, b) => {
                self.operand(a, statements);
                self.operand(b, statements);
            }
            Rvalue::InlineAsm { inputs, .. } | Rvalue::Aggregate(_, inputs) => {
                for input in inputs {
                    self.operand(input, statements);
                }
            }
            Rvalue::Discriminant(place)
            | Rvalue::DiscriminantForDrop(place)
            | Rvalue::Ref { place, .. }
            | Rvalue::Len { place, .. } => self.place(place, statements),
            Rvalue::Subslice { slice, start, end } => {
                for op in [slice, start, end] {
                    self.operand(op, statements);
                }
            }
            Rvalue::OffsetOf(..) => {}
        }
    }
    fn terminator(&self, kind: &mut TerminatorKind, statements: &mut Vec<Statement>) {
        match kind {
            TerminatorKind::Call { args, dest, .. } => {
                for arg in args {
                    self.operand(arg, statements);
                }
                self.place(dest, statements);
            }
            TerminatorKind::CallIndirect {
                callee, args, dest, ..
            } => {
                self.operand(callee, statements);
                for arg in args {
                    self.operand(arg, statements);
                }
                self.place(dest, statements);
            }
            TerminatorKind::Drop { place, .. } => self.place(place, statements),
            TerminatorKind::SwitchInt { discr, .. } => self.operand(discr, statements),
            TerminatorKind::Assert { cond, msg, .. } => {
                self.operand(cond, statements);
                match msg {
                    AssertMessage::DivisionByZero(a) | AssertMessage::RemainderByZero(a) => {
                        self.operand(a, statements)
                    }
                    AssertMessage::DivisionOverflow(a, b)
                    | AssertMessage::RemainderOverflow(a, b)
                    | AssertMessage::BoundsCheck { len: a, index: b } => {
                        self.operand(a, statements);
                        self.operand(b, statements);
                    }
                }
            }
            TerminatorKind::Goto(_)
            | TerminatorKind::Return
            | TerminatorKind::UnwindResume
            | TerminatorKind::UnwindTerminate
            | TerminatorKind::Unreachable => {}
        }
        targets(kind, |block| {
            BasicBlock::from_raw((block.index() as u32) + 1)
        });
    }
}
fn targets(kind: &mut TerminatorKind, map: impl Fn(BasicBlock) -> BasicBlock) {
    match kind {
        TerminatorKind::Goto(target)
        | TerminatorKind::Drop { target, .. }
        | TerminatorKind::Assert { target, .. } => *target = map(*target),
        TerminatorKind::Call { target, .. } | TerminatorKind::CallIndirect { target, .. } => {
            if let Some(target) = target {
                *target = map(*target);
            }
        }
        TerminatorKind::SwitchInt {
            targets, otherwise, ..
        } => {
            for (_, target) in targets {
                *target = map(*target);
            }
            *otherwise = map(*otherwise);
        }
        TerminatorKind::Return
        | TerminatorKind::UnwindResume
        | TerminatorKind::UnwindTerminate
        | TerminatorKind::Unreachable => {}
    }
}

fn resume(
    hir: &Hir,
    sigs: &Signatures,
    instance: Instance,
    source: &Source,
    dropping: bool,
) -> Body {
    let unwinding = source.panic_strategy == crate::PanicStrategy::Unwind;
    let signature =
        flux_solve::traits::instance_sig(&hir.items, sigs, instance.function, instance.args);
    let mut body = Body::empty(source.body.owner);
    local(&mut body, signature.ret, LocalKind::Return);
    for &param in &signature.params {
        local(&mut body, param, LocalKind::Param);
    }
    body.param_count = signature.params.len();
    let pointer = local(
        &mut body,
        Ty::raw_ptr(Mutability::Mut, source.frame),
        LocalKind::Temp,
    );
    let indices = source
        .body
        .locals
        .values()
        .map(|decl| local(&mut body, decl.ty, LocalKind::Temp))
        .collect();
    let rebase = Rebase {
        pointer,
        frame_fields: &source.frame_fields,
        indices,
    };
    let pointer_ty = body.locals[pointer].ty;
    block(
        &mut body,
        vec![assign(
            pointer.into(),
            Rvalue::Cast(Operand::Copy(Local::from_raw(1).into()), pointer_ty),
        )],
        TerminatorKind::Unreachable,
    );
    body.c_strings = source.body.c_strings.clone();
    body.promoted = source.body.promoted.clone();
    body.inline_constants = source.body.inline_constants.clone();
    for (_, data) in source.body.blocks.iter() {
        let mut statements = Vec::new();
        for statement in &data.statements {
            let mut statement = statement.clone();
            match &mut statement.kind {
                StatementKind::Assign(place, value) => {
                    rebase.place(place, &mut statements);
                    rebase.value(value, &mut statements);
                }
                StatementKind::PlaceMention(place) => rebase.place(place, &mut statements),
                StatementKind::StorageDead(local) => *local = rebase.indices[local.index()],
            }
            statements.push(statement);
        }
        let mut terminator = data.terminator.clone();
        rebase.terminator(&mut terminator.kind, &mut statements);
        if let UnwindAction::Cleanup(target) = &mut terminator.unwind {
            *target = BasicBlock::from_raw(target.into_raw() + 1);
        }
        if unwinding && !dropping && matches!(terminator.kind, TerminatorKind::UnwindResume) {
            statements.push(assign(state(pointer), Rvalue::Use(number(POISONED))));
        }
        body.blocks.alloc(BasicBlockData {
            statements,
            terminator,
        });
    }
    for (&block, &span) in &source.body.fn_spans {
        body.fn_spans
            .insert(BasicBlock::from_raw((block.index() as u32) + 1), span);
    }
    let mut dispatch = Vec::new();
    if dropping {
        let returned = BasicBlock::from_raw(body.blocks.len() as u32 + 1);
        let free = block(
            &mut body,
            vec![],
            TerminatorKind::Call {
                func: lang(&hir.items, "coroutine_free"),
                generic_args: &[],
                args: vec![Operand::Copy(Local::from_raw(1).into())],
                dest: Body::RETURN.into(),
                target: Some(returned),
            },
        );
        block(
            &mut body,
            vec![assign(
                Body::RETURN.into(),
                Rvalue::Use(Operand::Const(Constant::Unit)),
            )],
            TerminatorKind::Return,
        );
        let free_unwind = if unwinding {
            let resume = block(&mut body, vec![], TerminatorKind::UnwindResume);
            Some(block(
                &mut body,
                vec![],
                TerminatorKind::Call {
                    func: lang(&hir.items, "coroutine_free"),
                    generic_args: &[],
                    args: vec![Operand::Copy(Local::from_raw(1).into())],
                    dest: Body::RETURN.into(),
                    target: Some(resume),
                },
            ))
        } else {
            None
        };
        let unstarted = block(
            &mut body,
            vec![],
            TerminatorKind::Drop {
                place: frame_field_place(
                    pointer,
                    source.frame_fields[1].expect("capture param lives in frame"),
                ),
                target: free,
            },
        );
        if let Some(free_unwind) = free_unwind {
            body.blocks[unstarted].terminator.unwind = UnwindAction::Cleanup(free_unwind);
        }
        dispatch.push((0, unstarted));
        for (index, &(_, cancel)) in source.awaits.iter().enumerate() {
            dispatch.push((
                index as u128 + 1,
                BasicBlock::from_raw((cancel.index() as u32) + 1),
            ));
        }
        for data in body
            .blocks
            .values_mut()
            .skip(1)
            .take(source.body.blocks.len())
        {
            match data.terminator.kind {
                TerminatorKind::Return | TerminatorKind::Unreachable => {
                    data.terminator.kind = go(free);
                    data.terminator.unwind = UnwindAction::Unreachable;
                }
                TerminatorKind::UnwindResume => {
                    data.terminator.kind =
                        go(free_unwind.expect("unwind source has exceptional deallocation"));
                    data.terminator.unwind = UnwindAction::Unreachable;
                }
                TerminatorKind::UnwindTerminate => {} // Abort paths do not return to their owner.
                _ => {
                    if let Some(free_unwind) = free_unwind
                        && data.terminator.unwind == UnwindAction::Continue
                    {
                        data.terminator.unwind = UnwindAction::Cleanup(free_unwind);
                    }
                }
            }
        }
        body.blocks[Body::entry()].terminator.kind = TerminatorKind::SwitchInt {
            discr: Operand::Copy(state(pointer)),
            targets: dispatch,
            otherwise: free,
            variants: None,
        };
    } else {
        let TyKind::Adt(poll, _) = signature.ret.kind() else {
            unreachable!();
        };
        let future = hir.items.lang_traits[&Symbol::intern("future_trait")];
        let poll_method = hir.items.traits[future]
            .function(&hir.items, Symbol::intern("poll"))
            .expect("Future::poll");
        let pin = hir.items.lang_enums[&Symbol::intern("pin")];
        dispatch.push((0, BasicBlock::from_raw(1)));
        let old_blocks: Vec<_> = source.body.blocks.iter().map(|(id, _)| id).collect();
        for original in old_blocks {
            let current = BasicBlock::from_raw((original.index() as u32) + 1);
            if matches!(body.blocks[current].terminator.kind, TerminatorKind::Return) {
                body.blocks[current].statements.extend([
                    assign(state(pointer), Rvalue::Use(number(COMPLETE))),
                    assign(
                        Body::RETURN.into(),
                        Rvalue::Aggregate(
                            AggregateKind::Variant(poll.strukt, 0),
                            vec![Operand::Move(frame_field_place(
                                pointer,
                                source.frame_fields[0].expect("return slot lives in frame"),
                            ))],
                        ),
                    ),
                ]);
            }
        }
        for (index, &(old, _)) in source.awaits.iter().enumerate() {
            let current = BasicBlock::from_raw((old.index() as u32) + 1);
            let TerminatorKind::Call {
                args,
                generic_args,
                dest,
                target: Some(target),
                ..
            } = body.blocks[current].terminator.kind.clone()
            else {
                unreachable!();
            };
            let on_panic = body.blocks[current].terminator.unwind;
            let future = generic_args[0];
            let reference = Ty::new(TyKind::Ref(Mutability::Mut, future));
            let pin_ty = Ty::adt(pin, hir.items.structs[pin].name, &[reference]);
            let pinned = local(&mut body, pin_ty, LocalKind::Temp);
            let output = body.place_ty(&dest, sigs);
            let poll_ty = Ty::adt(poll.strukt, hir.items.structs[poll.strukt].name, &[output]);
            let result = local(&mut body, poll_ty, LocalKind::Temp);
            let tag = local(&mut body, Ty::int(IntTy::Isize), LocalKind::Temp);
            let mut prepare = Vec::new();
            let future_ref = if unwinding {
                let (Operand::Move(place) | Operand::Copy(place)) = &args[0] else {
                    panic!("await borrows a future place")
                };
                let reference = local(&mut body, reference, LocalKind::Temp);
                prepare.push(assign(
                    reference.into(),
                    Rvalue::Ref {
                        raw: false,
                        mutability: Mutability::Mut,
                        place: place.clone().deref(),
                        two_phase: false,
                    },
                ));
                Operand::Move(reference.into())
            } else {
                args[0].clone()
            };
            prepare.push(assign(
                pinned.into(),
                Rvalue::Aggregate(AggregateKind::Struct(pin), vec![future_ref]),
            ));
            let poll_block = block(
                &mut body,
                prepare,
                TerminatorKind::Call {
                    func: poll_method,
                    generic_args: Ty::list(&[future]),
                    args: vec![
                        Operand::Move(pinned.into()),
                        Operand::Copy(Local::from_raw(2).into()),
                    ],
                    dest: result.into(),
                    target: None,
                },
            );
            body.blocks[poll_block].terminator.unwind = on_panic;
            let decide = block(
                &mut body,
                vec![assign(tag.into(), Rvalue::Discriminant(result.into()))],
                TerminatorKind::Unreachable,
            );
            let ready = block(
                &mut body,
                vec![assign(
                    dest,
                    Rvalue::Use(Operand::Move(Place::from(result).downcast(0).field(0))),
                )],
                go(target),
            );
            let pending = block(
                &mut body,
                vec![
                    assign(state(pointer), Rvalue::Use(number(index as u64 + 1))),
                    assign(
                        Body::RETURN.into(),
                        Rvalue::Aggregate(AggregateKind::Variant(poll.strukt, 1), vec![]),
                    ),
                ],
                TerminatorKind::Return,
            );
            if let TerminatorKind::Call { target, .. } =
                &mut body.blocks[poll_block].terminator.kind
            {
                *target = Some(decide);
            }
            body.blocks[decide].terminator.kind = TerminatorKind::SwitchInt {
                discr: Operand::Copy(tag.into()),
                targets: vec![(0, ready)],
                otherwise: pending,
                variants: Some(poll.strukt),
            };
            body.blocks[current].terminator.kind = go(poll_block);
            body.blocks[current].terminator.unwind = UnwindAction::Unreachable;
            dispatch.push((index as u128 + 1, poll_block));
        }
        if unwinding {
            // Propagation-only calls also need to poison their still-owned frame.
            let continues: Vec<_> = body
                .blocks
                .iter()
                .filter_map(|(block, data)| {
                    (data.terminator.unwind == UnwindAction::Continue).then_some(block)
                })
                .collect();
            if !continues.is_empty() {
                let poison = block(
                    &mut body,
                    vec![assign(state(pointer), Rvalue::Use(number(POISONED)))],
                    TerminatorKind::UnwindResume,
                );
                for current in continues {
                    body.blocks[current].terminator.unwind = UnwindAction::Cleanup(poison);
                }
            }
        }
        if hir.items.panic_fn.is_some() {
            let completed = invalid_poll(
                hir,
                &mut body,
                "`async fn` resumed after completion",
                unwinding,
            );
            let poisoned = invalid_poll(
                hir,
                &mut body,
                "`async fn` resumed after panicking",
                unwinding,
            );
            dispatch.push((u128::from(COMPLETE), completed));
            dispatch.push((u128::from(POISONED), poisoned));
        }
        let invalid = block(&mut body, vec![], TerminatorKind::Unreachable);
        body.blocks[Body::entry()].terminator.kind = TerminatorKind::SwitchInt {
            discr: Operand::Copy(state(pointer)),
            targets: dispatch,
            otherwise: invalid,
            variants: None,
        };
    }
    // Drop dispatch enters only cancellation blocks. Compact unreachable code so
    // collection cannot instantiate awaits from the original forward body.
    crate::switches::compact_cfg(&mut body);
    body
}

/// An inactive frame cannot be polled again. Its panic must not re-enter old
/// cleanup or change the completion state, even if the caller catches it.
fn invalid_poll(hir: &Hir, body: &mut Body, message: &str, unwinding: bool) -> BasicBlock {
    let index = body.promoted.len() as u32;
    body.promoted.push(crate::eval::Value::Aggregate(
        message
            .bytes()
            .map(|byte| crate::eval::Value::Int {
                bits: u128::from(byte),
                ty: IntTy::U8,
            })
            .collect(),
    ));
    let unit = local(body, Ty::UNIT, LocalKind::Temp);
    let target = block(
        body,
        vec![],
        TerminatorKind::Call {
            func: hir
                .items
                .panic_fn
                .expect("coroutine repoll panics through core"),
            generic_args: &[],
            args: vec![Operand::Const(crate::Constant::Promoted {
                index,
                ty: Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)),
            })],
            dest: unit.into(),
            target: None,
        },
    );
    body.blocks[target].terminator.unwind = if unwinding {
        UnwindAction::Continue
    } else {
        UnwindAction::Unreachable
    };
    target
}

/// Heap-backed execution must still reject source futures whose Rust layout
/// would be recursive. Only storage retained at a suspension creates an edge;
/// owning pointers and references break inline layout dependencies.
pub(crate) fn check_recursive_layouts(
    hir: &Hir,
    sigs: &Signatures,
    closures: &rustc_hash::FxHashMap<(flux_ty::ClosureId, ClosureKind), Body>,
) -> Vec<flux_hir::Diagnostic> {
    use flux_ty::{ClosureId, ClosureOwner};
    use rustc_hash::{FxHashMap, FxHashSet};
    let source_body = |id: ClosureId| match id.owner {
        ClosureOwner::Function(f) => hir.body(f),
        ClosureOwner::Const(c) => hir.const_body(c),
    };
    let mut ids: Vec<_> = closures
        .keys()
        .filter_map(|&(id, kind)| {
            (kind == ClosureKind::FnOnce
                && source_body(id).is_some_and(|(body, _)| {
                    matches!(
                        body.exprs[body.closures[id.index as usize]],
                        flux_hir::Expr::Closure { is_async: true, .. }
                    )
                }))
            .then_some(id)
        })
        .collect();
    ids.sort_by_key(|id| {
        (
            match id.owner {
                ClosureOwner::Function(f) => (0, f.index()),
                ClosureOwner::Const(c) => (1, c.index()),
            },
            id.index,
        )
    });
    let indices: FxHashMap<_, _> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut graph = vec![Vec::new(); ids.len()];
    let mut exhausted = vec![false; ids.len()];
    for (index, id) in ids.iter().enumerate() {
        let body = &closures[&(*id, ClosureKind::FnOnce)];
        let mut types = Vec::new();
        // The closure's captured arguments exist even before its first poll.
        if let Some((_, local)) = body.locals.iter().find(|(_, l)| l.kind == LocalKind::Param)
            && let TyKind::Closure(_, args) = local.ty.kind()
        {
            types.extend(ClosureArgs::split(args).upvar_types().iter().copied());
        }
        let Some(storage) = crate::auto_traits::suspension_storage(hir, sigs, body) else {
            exhausted[index] = true;
            continue;
        };
        types.extend(storage);
        let mut pending: Vec<_> = types.into_iter().map(|ty| (ty, 0)).collect();
        let mut seen = FxHashSet::default();
        while let Some((ty, depth)) = pending.pop() {
            if depth > 64 {
                exhausted[index] = true;
                continue;
            }
            if !seen.insert(ty) {
                continue;
            }
            let mut push = |ty| pending.push((ty, depth + 1));
            match ty.kind() {
                TyKind::Opaque(opaque) => {
                    let normalized = flux_solve::traits::normalize(&hir.items, sigs, &[], ty);
                    if normalized != ty {
                        push(normalized);
                    } else if let Some(hidden) = sigs.hidden.get(&(opaque.function, opaque.index)) {
                        push(hidden.subst(opaque.args));
                    }
                }
                TyKind::Alias(_) => {
                    let normalized = flux_solve::traits::normalize(&hir.items, sigs, &[], ty);
                    if normalized != ty {
                        push(normalized);
                    }
                }
                TyKind::Adt(adt, args)
                    if flux_solve::is_lang_struct(&hir.items, adt.strukt, "coroutine") =>
                {
                    if let Some(capture) = args.first() {
                        if let TyKind::Closure(closure, _) = capture.kind()
                            && let Some(&target) = indices.get(&closure)
                        {
                            graph[index].push(target);
                        }
                        push(*capture);
                    }
                }
                TyKind::Adt(adt, args)
                    if !flux_solve::is_lang_struct(&hir.items, adt.strukt, "owned_box") =>
                {
                    if let Some(variants) = flux_solve::variants(sigs, ty) {
                        for fields in variants {
                            for &field in fields {
                                push(field);
                            }
                        }
                    } else {
                        for &field in flux_solve::field_types(sigs, adt.strukt, args) {
                            push(field);
                        }
                    }
                }
                TyKind::Closure(_, args) => {
                    for &capture in ClosureArgs::split(args).upvar_types() {
                        push(capture);
                    }
                }
                TyKind::Tuple(fields) => {
                    for &field in fields {
                        push(field);
                    }
                }
                TyKind::Array(element, _) => push(element),
                _ => {}
            }
        }
        graph[index].sort_unstable();
        graph[index].dedup();
    }
    let mut color = vec![0; ids.len()];
    let mut cyclic = vec![false; ids.len()];
    for root in 0..ids.len() {
        if color[root] != 0 {
            continue;
        }
        let mut stack = vec![(root, 0)];
        color[root] = 1;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if *next == graph[node].len() {
                color[node] = 2;
                stack.pop();
                continue;
            }
            let target = graph[node][*next];
            *next += 1;
            if color[target] == 0 {
                color[target] = 1;
                stack.push((target, 0));
            } else if color[target] == 1
                && let Some(start) = stack.iter().position(|&(node, _)| node == target)
            {
                for &(node, _) in &stack[start..] {
                    cyclic[node] = true;
                }
            }
        }
    }
    ids.iter()
        .enumerate()
        .filter_map(|(index, &id)| {
            if !cyclic[index] && !exhausted[index] {
                return None;
            }
            let (body, map) = source_body(id)?;
            let file = match id.owner {
                ClosureOwner::Function(f) => hir.items.functions[f].loc.file,
                ClosureOwner::Const(c) => hir.items.consts[c].loc.file,
            };
            Some(flux_hir::Diagnostic {
                file,
                range: (map.exprs.get(body.closures[id.index as usize]))
                    .copied()
                    .unwrap_or_default(),
                message: if cyclic[index] {
                    "recursion in an async function requires boxing"
                } else {
                    "async future layout expansion limit reached"
                }
                .into(),
            })
        })
        .collect()
}
