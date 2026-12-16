//! Builds MIR from a type-checked HIR body.

use flux_arena::{Arena, ArenaMap};
use flux_hir::{
    ArithOp, BinaryOp, Binding, BindingId, CmpOp, ConstId, Expr, ExprId, FunctionId, Hir, ItemTree,
    Literal, LogicOp, MatchArm, Pat, PatId, RecordTarget, Res, Stmt, StructId, StructKind, UnaryOp,
};
use flux_intern::Symbol;
use flux_syntax::TextRange;
use flux_ty::{
    ClosureOwner, GenericArgs, InferenceResult, IntTy, Mutability, Ty, TyKind, TypedFile,
};

use crate::imported::ImportedMir;
use crate::{
    AggregateKind, AssertMessage, BasicBlock, BasicBlockData, BinOp, Body, CaptureUse, Constant,
    FileMir, FunctionBodies, Local, LocalDecl, LocalKind, Operand, Place, PlaceTy, ProjectionElem,
    Rvalue, Statement, StatementKind, Terminator, TerminatorKind, UnOp,
};

mod expr;
mod guard;
mod pat;
mod pipeline;
mod promote;

pub(crate) use pipeline::{
    Built, BuiltClosure, build_const, build_function_with_imports, eval_failures,
};
pub use pipeline::{
    CheckedFunction, build, build_closure_with_panic_strategy, build_file, build_file_from,
    build_file_from_owned, build_file_from_owned_with_panic_strategy,
    build_file_from_owned_with_workers, build_file_from_with_panic_strategy,
    build_file_with_panic_strategy, build_file_with_roots,
    build_file_with_roots_and_panic_strategy, build_local_file_from_with_workers,
    build_local_file_reusing, build_with_panic_strategy, check_clean_bodies,
    check_clean_bodies_from, check_isolated_function, checked_isolated_function,
    closure_shims_with_panic_strategy,
};
use pipeline::{Item, build_body};
const MIN_BODY_CHECKS_PER_WORKER: usize = 64;

fn record_variant(target: RecordTarget, ty: Ty) -> Option<(StructId, u32)> {
    match target {
        RecordTarget::Nominal(strukt, variant) => Some((strukt, variant)),
        RecordTarget::Associated(_) => match ty.kind() {
            TyKind::Adt(adt, _) => Some((adt.strukt, 0)),
            _ => None,
        },
    }
}

/// Proves that a constant spread's value carries no destructor work from
/// its constructors. An opaque initializer, including a const call, keeps
/// the ordinary drop check.
fn const_value_is_dropless(
    hir: &Hir,
    typed: &TypedFile,
    body: &flux_hir::Body,
    types: &InferenceResult,
    expr: ExprId,
    active: &mut rustc_hash::FxHashSet<ConstId>,
) -> bool {
    let Some(&ty) = types.expr_types.get(expr) else {
        return false;
    };
    if ty == Ty::ERROR {
        return false;
    }
    if !flux_solve::traits::needs_drop(&hir.items, &typed.sigs, &[], ty) {
        return true;
    }
    let TyKind::Adt(adt, _) = ty.kind() else {
        return false;
    };
    if flux_solve::traits::drop_impl(&hir.items, &typed.sigs, adt.strukt).is_some() {
        return false;
    }
    let mut input_is_dropless =
        |input| const_value_is_dropless(hir, typed, body, types, input, active);
    match body.exprs[expr] {
        Expr::Path(Res::Struct(_) | Res::Variant(..)) => true,
        Expr::Record {
            fields,
            spread: None,
            ..
        } => body.lists[fields]
            .iter()
            .all(|&(_, value)| input_is_dropless(value)),
        Expr::Call { callee, args }
            if matches!(
                body.exprs[callee],
                Expr::Path(Res::Struct(_) | Res::Variant(..))
            ) =>
        {
            body.lists[args].iter().copied().all(input_is_dropless)
        }
        Expr::Block {
            stmts,
            tail: Some(tail),
            ..
        } if body.lists[stmts].is_empty() => input_is_dropless(tail),
        Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. })) => {
            let konst = match (types.consts.get(expr), res) {
                (Some(instance), _) => instance.konst,
                (None, Res::Const(konst)) => konst,
                _ => return false,
            };
            let (Some((body, _)), Some(types)) = (hir.const_body(konst), typed.consts.get(konst))
            else {
                return false;
            };
            if !active.insert(konst) {
                return false;
            }
            let proven = const_value_is_dropless(hir, typed, body, types, body.root, active);
            active.remove(&konst);
            proven
        }
        _ => false,
    }
}

/// The code of a guard: the statements of `entry` from `from` on, and the
/// blocks `blocks`, which lead to `pass` if the guard holds.
struct GuardCode {
    entry: BasicBlock,
    from: usize,
    blocks: std::ops::Range<usize>,
    pass: BasicBlock,
    /// The places bound by value, which the guard sees by reference, and
    /// the binding's name if the guard uses the place for it.
    values: Vec<(Place, Option<Symbol>)>,
    /// The locals bound before the guard, immutable until it passes.
    fixed: Vec<Local>,
}

/// How a guard changes a place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardWrite {
    Assign,
    Borrow,
    Move,
}

/// A place a pattern is matched against. In a closure it may be one the
/// closure captures only parts of: `|| match r { S { v } => .. }`
/// captures `(*r).v`, not `r`. Such a place is resolved to what the
/// closure captures as the pattern goes into it, where it is read.
#[derive(Clone)]
enum PatPlace {
    Place(Place),
    Upvar(BindingId, Vec<flux_ty::CaptureProj>),
}

impl PatPlace {
    fn deref(&self) -> PatPlace {
        match self {
            PatPlace::Place(place) => PatPlace::Place(place.deref()),
            PatPlace::Upvar(binding, proj) => {
                let mut proj = proj.clone();
                proj.push(flux_ty::CaptureProj::Deref);
                PatPlace::Upvar(*binding, proj)
            }
        }
    }

    fn field(&self, index: u32) -> PatPlace {
        match self {
            PatPlace::Place(place) => PatPlace::Place(place.field(index)),
            PatPlace::Upvar(binding, proj) => {
                let mut proj = proj.clone();
                proj.push(flux_ty::CaptureProj::Field(index));
                PatPlace::Upvar(*binding, proj)
            }
        }
    }
}

impl From<Place> for PatPlace {
    fn from(place: Place) -> Self {
        PatPlace::Place(place)
    }
}

/// Where control goes once a pattern matched: the block, the place each
/// binding binds, and where to go to try the next way of matching (the
/// next alternative of an or-pattern) if a guard fails.
struct Exit {
    block: BasicBlock,
    binds: Vec<(BindingId, Place, Option<Mutability>)>,
    resume: BasicBlock,
}

/// The patterns of a tuple or tuple struct pattern with the indices of
/// the fields they match, of `count`, around `..` at `rest`.
fn positions(
    pats: &[PatId],
    rest: Option<u32>,
    count: usize,
) -> impl Iterator<Item = (u32, PatId)> + '_ {
    pats.iter().enumerate().map(move |(i, &p)| {
        let index = match rest {
            Some(rest) if i >= rest as usize => count - (pats.len() - i),
            _ => i,
        };
        (index as u32, p)
    })
}

/// A scope whose locals are dropped, in reverse order, when it ends.
struct Scope {
    kind: ScopeKind,
    /// Each with where it was made: its binding, or its expression.
    locals: Vec<(Local, TextRange)>,
    /// The values of operands, which drop before `locals`: each is moved
    /// into the expression it is an operand of, unless a later operand
    /// leaves first.
    operands: Vec<(Local, TextRange)>,
    /// Bindings declared in this scope's copy of the source.
    bindings: Vec<BindingId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    /// The parameters, which drop after everything else.
    Function,
    /// A block's bindings, which also die (`StorageDead`), and the
    /// temporaries extended to live as long as them.
    Block,
    /// The temporaries of a statement, of a block's tail (dropped before
    /// its bindings, as in edition 2024), or of a condition.
    Temps,
}

#[derive(Clone)]
struct LoopScope {
    break_block: BasicBlock,
    continue_block: BasicBlock,
    /// Where `break value` stores the value.
    dest: Place,
    /// How many scopes were open outside the loop or block; leaving it ends the
    /// others.
    scope_depth: usize,
}

struct Builder<'a> {
    panic_strategy: crate::PanicStrategy,
    unwind_can_escape: bool,
    /// Shared lexical cleanup suffixes, keyed by the local and continuation.
    cleanup_suffixes: rustc_hash::FxHashMap<(Local, BasicBlock), BasicBlock>,
    /// How many values deep the one being made is in its temporary scope's
    /// expression.
    value_depth: u32,
    /// The local a scope's end drops: those declared after it are gone.
    leaving: Option<Local>,
    unwind_resume: Option<BasicBlock>,
    hir: &'a Hir,
    typed: &'a TypedFile,
    imported: Option<&'a ImportedMir>,
    items: &'a ItemTree,
    body: &'a flux_hir::Body,
    source_map: &'a flux_hir::BodySourceMap,
    types: &'a InferenceResult,
    // Function closures have parent region rows. Constant-owned closures
    // still lack an enclosing function namespace for written lifetime args.
    const_closure: Option<flux_hir::ConstId>,
    /// Initializers may retain immutable constant-call temporaries. Const fn
    /// bodies and closure bodies still follow ordinary temporary lifetimes.
    const_initializer: bool,
    const_context: bool,
    /// Temporary spread bases whose actual constructors have trivial drops.
    dropless_spreads: rustc_hash::FxHashSet<Local>,
    locals: Arena<LocalDecl>,
    call_regions: ArenaMap<BasicBlockData, flux_ty::regions::TypeArgRegions>,
    item_callees: ArenaMap<BasicBlockData, Place>,
    item_reifications: ArenaMap<LocalDecl, Local>,
    operand_type_args: ArenaMap<LocalDecl, flux_ty::regions::TypeArgRegions>,
    region_annotations: Vec<(Local, Box<[flux_ty::regions::Region]>, TextRange)>,
    region_relations: Vec<(Place, Place, flux_ty::regions::Variance, TextRange)>,
    /// Blocks under construction; a block is finished once it has a
    /// terminator.
    blocks: Vec<(Vec<Statement>, Option<Terminator>)>,
    /// The block being appended to; `None` right after a terminator, until
    /// code needs a block again (then it starts an unreachable one).
    current: Option<BasicBlock>,
    binding_locals: ArenaMap<Binding, Local>,
    annotation_locals: ArenaMap<Pat, Local>,
    /// Each binding's pattern, where it is reported.
    binding_ranges: ArenaMap<Binding, TextRange>,
    /// While lowering a guard, the bindings of its arm that bind values
    /// that are not `Copy`: the places they will bind, which the guard
    /// reads instead, as rustc's guards see them by reference.
    guard_places: ArenaMap<Binding, Place>,
    /// While lowering a guard, the bindings of it and of the guards around
    /// it, including those of `Copy` values.
    guard_bindings: Vec<BindingId>,
    /// While lowering a `match` with guards, the places its patterns test.
    tested: Option<Vec<Place>>,
    /// The writes in guards of the places matched, and how rustc reports
    /// each: the words before and after the place.
    guard_writes: Vec<(TextRange, &'static str, Place, &'static str)>,
    /// Errors found while building: what a guard may not do.
    errors: Vec<flux_hir::Diagnostic>,
    loops: ArenaMap<Expr, LoopScope>,
    /// The enclosing scopes, innermost last.
    scopes: Vec<Scope>,
    /// A pre-2024 block tail's immediate temporaries belong to its enclosing
    /// temporary scope. Nested statements still introduce their own scopes.
    temporary_scope_override: Option<(usize, usize)>,
    c_strings: Vec<Box<[u8]>>,
    /// The bounds in scope, elaborated: what is `Copy`, and what needs
    /// dropping.
    env: Vec<flux_ty::Predicate>,
    /// What the bounds in scope say associated types are: the types of
    /// fields like `T::Out`.
    projections: Vec<flux_ty::traits::Projection>,
    /// In a `let` initializer, the borrows whose temporaries live as long
    /// as the `let`'s bindings: `&make()` in `let r = &make();`.
    extended_refs: Vec<ExprId>,
    /// Where those temporaries go: a block scope, and the position of the
    /// `let`'s bindings in it, before which they are dropped.
    extend_at: Option<(usize, usize)>,
    /// Lowering the place of one of those borrows: its temporary is
    /// extended.
    extending: bool,
    /// Whether each type asked about needs dropping, which may take the
    /// trait solver.
    needs_drop: std::cell::RefCell<rustc_hash::FxHashMap<Ty, bool>>,
    /// In a closure's body, what it captures and where each is, through
    /// `self`: the place itself if captured by value, else what the
    /// reference to it points to.
    upvars: Vec<(flux_ty::Capture, Place)>,
    /// [`Body::capture_uses`].
    capture_uses: Vec<CaptureUse>,
    /// The temporaries that may be borrowed, which die where their
    /// scope ends.
    storage_temps: rustc_hash::FxHashSet<Local>,
    /// Explicit argument positions whose implicit mutable reborrows reserve
    /// their loans until the call. Explicit `&mut` expressions stay immediate.
    call_arguments: rustc_hash::FxHashSet<ExprId>,
    /// [`Body::promoted`].
    promoted: Vec<crate::eval::Value>,
    inline_constants: Vec<Body>,
    item: Item,
    inline_root: Option<ExprId>,
    /// [`Body::bugs`].
    bugs: Vec<(TextRange, &'static str)>,
    /// [`Body::fn_spans`].
    fn_spans: rustc_hash::FxHashMap<BasicBlock, u32>,
}

/// Whether `expr` denotes a place: a local, a field or element of one, or
/// what a pointer points to.
/// Whether type `ty`, as written, has a reference.
fn has_ref(ty: &flux_hir::TypeRef) -> bool {
    use flux_hir::TypeRef as T;
    match ty {
        T::Ref { .. } => true,
        T::Tuple(list) => list.iter().any(has_ref),
        T::Ptr { pointee, .. } | T::Array { elem: pointee, .. } | T::Slice(pointee) => {
            has_ref(pointee)
        }
        T::Path(path) => path
            .args
            .iter()
            .flatten()
            .any(|a| !a.lifetimes.is_empty() || a.types.iter().any(has_ref)),
        // A trait object's lifetime bound.
        T::Dyn(_) => true,
        T::FnPtr { .. }
        | T::Never
        | T::Infer
        | T::Const(_)
        | T::ImplTrait(_)
        | T::ImplParam(_)
        | T::Opaque(_)
        | T::Error => false,
    }
}

fn is_place(body: &flux_hir::Body, types: &InferenceResult, expr: ExprId) -> bool {
    match body.exprs[expr] {
        Expr::Path(Res::Local(_) | Res::Static(_)) => true,
        Expr::Field { expr: base, .. } | Expr::Index { base, .. } => {
            types.field_derefs.get(expr).is_some()
                || types.overloads.get(expr).is_some()
                || is_place(body, types, base)
        }
        Expr::Unary {
            op: UnaryOp::Deref, ..
        } => true,
        _ => false,
    }
}

impl Builder<'_> {
    fn range(&self, expr: ExprId) -> TextRange {
        self.source_map.exprs.get(expr).copied().unwrap_or_default()
    }

    fn pat_range(&self, pat: PatId) -> TextRange {
        self.source_map.pats.get(pat).copied().unwrap_or_default()
    }

    /// The type of `expr`'s value where it is used: a function item that
    /// coerces to a pointer is the pointer.
    fn expr_ty(&self, expr: ExprId) -> Ty {
        self.types
            .reified
            .get(expr)
            .copied()
            .unwrap_or_else(|| self.own_ty(expr))
    }

    /// The type of `expr` itself, before coercions.
    fn own_ty(&self, expr: ExprId) -> Ty {
        self.types
            .expr_types
            .get(expr)
            .copied()
            .unwrap_or(Ty::ERROR)
    }

    /// The type of the value `expr` gives its context: an array reference
    /// unsized to a slice reference is one, a `&mut T` reborrowed as a
    /// `&T` is that, and a `&&T` deref-coerced to a `&T` is that.
    fn value_ty(&self, expr: ExprId) -> Ty {
        if let Some(&ty) = self.types.never_coercions.get(expr) {
            return ty;
        }
        if let Some(&ty) = self.types.unsizes.get(expr) {
            return ty;
        }
        let ty = self.expr_ty(expr);
        let Some(&m) = self.types.reborrows.get(expr) else {
            return ty;
        };
        let derefs = self.types.deref_coercions.get(expr).copied().unwrap_or(1);
        let overloads = self.types.coercion_derefs.get(expr).map_or(&[][..], |s| s);
        let mut pointee = ty;
        for step in 0..derefs {
            if let Some(o) = overloads.iter().find(|o| o.step == step) {
                pointee = o.target;
                continue;
            }
            match pointee.kind() {
                TyKind::Ref(_, inner) => pointee = inner,
                TyKind::Adt(..) if let Some(inner) = flux_solve::box_pointee(pointee) => {
                    pointee = inner
                }
                _ => return ty,
            }
        }
        Ty::new(TyKind::Ref(m, pointee))
    }

    fn new_block(&mut self) -> BasicBlock {
        self.blocks.push((Vec::new(), None));
        BasicBlock::from_raw(self.blocks.len() as u32 - 1)
    }

    /// The block to append to, starting a fresh (unreachable) one after a
    /// terminator.
    fn block(&mut self) -> BasicBlock {
        match self.current {
            Some(block) => block,
            None => {
                let block = self.new_block();
                self.current = Some(block);
                block
            }
        }
    }

    fn temp(&mut self, ty: Ty) -> Local {
        self.locals.alloc(LocalDecl {
            ty,
            kind: LocalKind::Temp,
        })
    }

    fn temporary_scope(&self) -> usize {
        match self.temporary_scope_override {
            Some((depth, target)) if self.scopes.len() == depth => target,
            _ => self.scopes.len() - 1,
        }
    }

    /// A temporary holding `expr`'s value, evaluated now, for an expression
    /// to use as an operand. If its type needs it, it is dropped where the
    /// innermost scope ends, before the places borrowed there.
    fn temp_for(&mut self, expr: ExprId) -> Local {
        let ty = self.value_ty(expr);
        let temp = self.temp(ty);
        self.lower_into(expr, &temp.into());
        if self.needs_drop(ty) {
            self.drop_operand(temp, self.range(expr));
        }
        temp
    }

    /// Drops `operand` when its expression's scope ends, if that comes
    /// before it is moved. The scope of a temporary scope's own expression
    /// is the one its temporaries are in too.
    fn drop_operand(&mut self, operand: Local, range: TextRange) {
        let scope = self.temporary_scope();
        let scope = &mut self.scopes[scope];
        if self.value_depth == 1 {
            scope.locals.push((operand, range));
        } else {
            scope.operands.push((operand, range));
        }
    }

    fn needs_drop(&self, ty: Ty) -> bool {
        if let Some(&known) = self.needs_drop.borrow().get(&ty) {
            return known;
        }
        let needs = flux_solve::traits::needs_drop(self.items, &self.typed.sigs, &self.env, ty);
        self.needs_drop.borrow_mut().insert(ty, needs);
        needs
    }

    /// Runs `f` in a new scope of `kind`, then ends it.
    fn scoped<R>(
        &mut self,
        kind: ScopeKind,
        range: TextRange,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.scopes.push(Scope {
            kind,
            locals: Vec::new(),
            operands: Vec::new(),
            bindings: Vec::new(),
        });
        let outer = self.value_depth;
        if kind == ScopeKind::Temps {
            self.value_depth = 0;
        }
        let result = f(self);
        self.value_depth = outer;
        let depth = self.scopes.len() - 1;
        self.leave_scopes(depth, true, range);
        self.pop_scopes(depth);
        result
    }

    fn pop_scopes(&mut self, depth: usize) {
        for scope in self.scopes.drain(depth..) {
            for binding in scope.bindings {
                self.binding_locals.remove(binding);
            }
        }
    }

    /// Drops `place` here.
    fn drop_place(&mut self, place: Place, range: TextRange) {
        if self.current.is_none() {
            return;
        }
        let target = self.new_block();
        self.terminate(TerminatorKind::Drop { place, target }, range);
        self.current = Some(target);
    }

    /// Drops the value in `place`, at `drop_range`, and stores `value` there,
    /// also if the drop unwinds: `place`'s owner drops what it holds.
    fn drop_and_replace(
        &mut self,
        place: &Place,
        value: Operand,
        drop_range: TextRange,
        range: TextRange,
    ) {
        let block = self.block();
        self.drop_place(place.clone(), drop_range);
        if let Some(Terminator {
            unwind: crate::UnwindAction::Cleanup(cleanup),
            ..
        }) = self.blocks[block.index()].1
        {
            let replace = self.new_block();
            self.blocks[replace.index()] = (
                vec![Statement {
                    kind: StatementKind::Assign(place.clone(), Rvalue::Use(value.clone())),
                    range,
                }],
                Some(Terminator {
                    kind: TerminatorKind::Goto(cleanup),
                    unwind: crate::UnwindAction::Unreachable,
                    range,
                }),
            );
            let drop = self.blocks[block.index()]
                .1
                .as_mut()
                .expect("just terminated");
            drop.unwind = crate::UnwindAction::Cleanup(replace);
        }
        self.assign(place, Rvalue::Use(value), range);
    }

    fn assign(&mut self, dest: &Place, rvalue: Rvalue, range: TextRange) {
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::Assign(dest.clone(), rvalue),
            range,
        });
    }

    /// Stores `()` in `dest`, unless the code is unreachable or `dest` is
    /// of type `!`: the end of a block that diverged.
    fn assign_unit(&mut self, dest: &Place, range: TextRange) {
        if self.current.is_none() || self.place_ty(dest) == Ty::NEVER {
            return;
        }
        self.assign(dest, Rvalue::Use(Operand::Const(Constant::Unit)), range);
    }

    /// Reads `place`: copies a `Copy` value, moves any other.
    fn read(&self, place: Place) -> Operand {
        let ty = self.place_ty(&place);
        if self.is_copy(ty) {
            Operand::Copy(place)
        } else {
            Operand::Move(place)
        }
    }

    pub(super) fn is_copy(&self, ty: Ty) -> bool {
        let unsized_params = self.unsized_params();
        flux_solve::traits::is_copy_in_env(
            self.items,
            &self.typed.sigs,
            &self.env,
            &self.projections,
            &unsized_params,
            ty,
        )
    }

    fn unsized_params(&self) -> Vec<bool> {
        match self.item {
            Item::Function(function, _) | Item::Closure(ClosureOwner::Function(function), _, _) => {
                let data = &self.items.functions[function];
                flux_solve::unsized_params(self.items, data.owner, &data.generics)
            }
            Item::Const(konst) | Item::Closure(ClosureOwner::Const(konst), _, _) => {
                flux_solve::unsized_params(
                    self.items,
                    self.items.consts[konst].owner,
                    &flux_hir::Generics::default(),
                )
            }
        }
    }

    fn place_ty(&self, place: &Place) -> Ty {
        PlaceTy::from(self.locals[place.local].ty).project_path(
            &place.projection,
            &self.typed.sigs,
            |ty| self.normalize(ty),
        )
    }

    /// Leaves the scopes from `depth` in, if the code is reachable:
    /// drops their locals, innermost first, and with `kill`, ends their
    /// bindings' storage, at `range`.
    fn leave_scopes(&mut self, depth: usize, kill: bool, range: TextRange) {
        let locals: Vec<(Local, TextRange, bool)> = self.scopes[depth..]
            .iter()
            .rev()
            .flat_map(|scope| {
                let block = scope.kind == ScopeKind::Block;
                (scope.locals.iter().chain(&scope.operands).rev()).map(move |&(l, r)| (l, r, block))
            })
            .collect();
        for (local, at, block) in locals {
            if self.current.is_none() {
                return;
            }
            self.end_local(local, at, kill, block, range);
        }
    }

    fn end_local(
        &mut self,
        local: Local,
        at: TextRange,
        kill: bool,
        block: bool,
        range: TextRange,
    ) {
        if self.needs_drop(self.locals[local].ty) {
            let outer = self.leaving.replace(local);
            self.drop_place(local.into(), at);
            self.leaving = outer;
        }
        if !kill {
            return;
        }
        let user = matches!(self.locals[local].kind, LocalKind::User { .. });
        let dead_at = if block && user {
            range
        } else if self.storage_temps.contains(&local) {
            // Report a temporary dropped while borrowed where it was made.
            at
        } else {
            return;
        };
        let block = self.block();
        self.blocks[block.index()].0.push(Statement {
            kind: StatementKind::StorageDead(local),
            range: dead_at,
        });
    }

    fn terminate(&mut self, kind: TerminatorKind, range: TextRange) {
        let block = self.block();
        let can_unwind = self.panic_strategy == crate::PanicStrategy::Unwind
            && match &kind {
                TerminatorKind::Call { func, .. } => self.items.functions[*func].abi.can_unwind(),
                TerminatorKind::CallIndirect { callee, .. } => {
                    let ty = match callee {
                        Operand::Copy(place) | Operand::Move(place) => self.place_ty(place),
                        Operand::Const(constant) => constant.ty(),
                    };
                    ty.fn_sig()
                        .expect("indirect callee is a function pointer")
                        .abi
                        .can_unwind()
                }
                TerminatorKind::Drop { .. } | TerminatorKind::Assert { .. } => true,
                _ => false,
            };
        let unwind = if can_unwind {
            crate::UnwindAction::Cleanup(self.cleanup_ladder(range))
        } else {
            crate::UnwindAction::Unreachable
        };
        self.blocks[block.index()].1 = Some(Terminator {
            unwind,
            kind,
            range,
        });
        self.current = None;
    }

    /// A panic owns every still-live local in reverse scope order. Drop
    /// elaboration removes moved values and guards conditional initialization.
    fn cleanup_ladder(&mut self, range: TextRange) -> BasicBlock {
        let mut next = if let Some(resume) = self.unwind_resume {
            resume
        } else {
            let resume = self.new_block();
            self.blocks[resume.index()].1 = Some(Terminator {
                kind: if self.unwind_can_escape {
                    TerminatorKind::UnwindResume
                } else {
                    TerminatorKind::UnwindTerminate
                },
                unwind: crate::UnwindAction::Unreachable,
                range,
            });
            self.unwind_resume = Some(resume);
            resume
        };
        // The return slot is not a lexical local. Like rustc, unwinding an
        // epilogue cleans up the active scopes without dropping that slot.
        let mut locals: Vec<(Local, TextRange)> = self
            .scopes
            .iter()
            .flat_map(|scope| scope.locals.iter().chain(&scope.operands).copied())
            .filter(|(local, _)| self.needs_drop(self.locals[*local].ty))
            .collect();
        if let Some(leaving) = self.leaving
            && let Some(last) = locals.iter().position(|&(local, _)| local == leaving)
        {
            locals.truncate(last);
        }
        for (local, at) in locals {
            next = if let Some(&block) = self.cleanup_suffixes.get(&(local, next)) {
                block
            } else {
                let block = self.new_block();
                self.blocks[block.index()].1 = Some(Terminator {
                    kind: TerminatorKind::Drop {
                        place: local.into(),
                        target: next,
                    },
                    unwind: crate::UnwindAction::Terminate,
                    range: at,
                });
                self.cleanup_suffixes.insert((local, next), block);
                block
            };
        }
        next
    }

    fn goto(&mut self, target: BasicBlock, range: TextRange) {
        if self.current.is_some() {
            self.terminate(TerminatorKind::Goto(target), range);
        }
    }

    /// Evaluates `expr` to an operand: constants directly, anything else
    /// into a new temporary.
    fn lower_operand(&mut self, expr: ExprId) -> Operand {
        // A constant reference to an array coerced to one to a slice
        // (`f(b"ab")`) is unsized first.
        if self.types.unsizes.get(expr).is_some() || self.types.never_coercions.get(expr).is_some()
        {
            let temp = self.temp_for(expr);
            return self.read(temp.into());
        }
        self.direct_operand(expr)
    }

    /// `expr`'s value as an operand, without its coercions: a constant
    /// itself, anything else read from a temporary.
    fn direct_operand(&mut self, expr: ExprId) -> Operand {
        match &self.body.exprs[expr] {
            Expr::Literal(literal) => Operand::Const(self.constant(literal, expr)),
            Expr::Tuple(fields) if fields.is_empty() => Operand::Const(Constant::Unit),
            // A negated literal is one constant, as in rustc: `-128i8`
            // does not negate 128.
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } if matches!(
                self.body.exprs[*operand],
                Expr::Literal(Literal::Int { .. })
            ) =>
            {
                let (Expr::Literal(Literal::Int { value, .. }), Some(ty)) =
                    (&self.body.exprs[*operand], self.expr_ty(expr).as_int())
                else {
                    unreachable!("checked above")
                };
                Operand::Const(Constant::int((*value as i128).wrapping_neg(), ty))
            }
            Expr::Path(Res::ConstParam(_))
                if let Some(&param) = self.types.const_params.get(expr) =>
            {
                Operand::Const(Constant::of_ty_const(param, self.expr_ty(expr)))
            }
            Expr::Path(res @ (Res::Const(_) | Res::Assoc { .. }))
                if self.types.reborrows.get(expr).is_none()
                    && self.types.const_arg_regions.get(expr).is_none()
                    && let Some(c) = self.const_of(expr, *res) =>
            {
                Operand::Const(Constant::Item {
                    id: c.konst,
                    args: c.args,
                    ty: self.expr_ty(expr),
                })
            }
            _ => {
                let temp = self.temp_for(expr);
                self.read(temp.into())
            }
        }
    }

    /// The place `expr` denotes: itself if it is a place expression,
    /// otherwise a temporary holding its value.
    fn lower_place(&mut self, expr: ExprId) -> Place {
        if let Some(place) = self.upvar_place(expr) {
            return place;
        }
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(binding)) if self.guard_places.get(binding).is_some() => {
                self.guard_places[binding].clone()
            }
            Expr::Path(Res::Local(binding)) if self.binding_locals.get(binding).is_some() => {
                self.binding_locals[binding].into()
            }
            Expr::Field { expr: base, .. } => {
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                let overloads = self.overloads_of(expr);
                self.lower_place_deref(base, derefs, &overloads)
                    .field(self.field_index(expr))
            }
            Expr::Unary {
                op: UnaryOp::Deref,
                operand,
            } => {
                let overloads = self.overloads_of(expr);
                self.lower_place_deref(operand, 1, &overloads)
            }
            Expr::Index { base, index } if let Some(&instance) = self.types.overloads.get(expr) => {
                self.overloaded_index(expr, (base, index), instance)
            }
            Expr::Index { base, index } => {
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                let overloads = self.overloads_of(expr);
                let place = self.lower_place_deref(base, derefs, &overloads);
                self.index(place, index, self.range(expr))
            }
            Expr::Path(Res::Static(id)) => self.static_place(id, self.range(expr)),
            // Neither declared here nor captured: evaluating it for a
            // temporary would come back here.
            Expr::Path(Res::Local(_)) => {
                let range = self.range(expr);
                self.bug("a local neither declared nor captured", range);
                self.temp(self.value_ty(expr)).into()
            }
            _ => {
                // A temporary that may be borrowed dies where its scope
                // ends (`StorageDead`), whether it needs dropping or not.
                let temp = match (std::mem::take(&mut self.extending), self.extend_at) {
                    (true, Some((scope, at))) => {
                        let ty = self.value_ty(expr);
                        let temp = self.temp(ty);
                        self.lower_into(expr, &temp.into());
                        if scope != usize::MAX {
                            let range = self.range(expr);
                            let at = at.min(self.scopes[scope].locals.len());
                            self.scopes[scope].locals.insert(at, (temp, range));
                            self.extend_at = Some((scope, at + 1));
                        }
                        temp
                    }
                    _ => {
                        let temp = self.temp(self.value_ty(expr));
                        self.lower_into(expr, &temp.into());
                        let range = self.range(expr);
                        let scope = self.temporary_scope();
                        self.scopes[scope].locals.push((temp, range));
                        temp
                    }
                };
                self.storage_temps.insert(temp);
                temp.into()
            }
        }
    }

    /// `base[index]` through `Index::index(&base, index)` or
    /// `IndexMut::index_mut(&mut base, index)`, as type checking chose:
    /// the place the reference it returns points to. As in rustc, the
    /// base is borrowed before the index is evaluated, and not two-phase
    /// (`&mut a[..a.len()]` is E0502); it is unsized if it is an array
    /// indexed as a slice.
    fn overloaded_index(
        &mut self,
        expr: ExprId,
        (base, index): (ExprId, ExprId),
        instance: flux_ty::Instance,
    ) -> Place {
        // Promote the receiver's storage before indexing. The index and its
        // bounds checks still evaluate at runtime.
        let promoted = if self.types.field_derefs.get(expr).copied().unwrap_or(0) == 0
            && self.overloads_of(expr).is_empty()
        {
            if self.items.functions[instance.function].name.as_str() == "index_mut" {
                self.promoted_literal_place(base, Mutability::Mut)
            } else {
                self.promoted_const_place(base)
            }
        } else {
            None
        };
        self.overloaded_index_from(expr, (base, index), instance, promoted)
    }

    fn overloaded_index_from(
        &mut self,
        expr: ExprId,
        (base, index): (ExprId, ExprId),
        instance: flux_ty::Instance,
        promoted_base: Option<Place>,
    ) -> Place {
        let range = self.range(expr);
        let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
        let overloads = self.overloads_of(expr);
        let place =
            promoted_base.unwrap_or_else(|| self.lower_place_deref(base, derefs, &overloads));
        let mutability = if self.items.functions[instance.function].name.as_str() == "index_mut" {
            Mutability::Mut
        } else {
            Mutability::Not
        };
        let ty = self.place_ty(&place);
        let reference = self.temp(Ty::new(TyKind::Ref(mutability, ty)));
        let borrow = Rvalue::Ref {
            raw: false,
            mutability,
            place,
            two_phase: false,
        };
        self.assign(&reference.into(), borrow, range);
        let mut receiver = reference;
        if self.types.unsized_indices.get(expr).is_some()
            && let TyKind::Array(elem, _) = ty.kind()
        {
            let slice = Ty::new(TyKind::Ref(mutability, Ty::slice(elem)));
            let unsized_ = self.temp(slice);
            let operand = self.read(reference.into());
            self.assign(&unsized_.into(), Rvalue::Unsize(operand, slice), range);
            receiver = unsized_;
        }
        // Only the base of an extended borrow's operand is extended.
        self.extending = false;
        let index = self.lower_operand(index);
        let output = Ty::new(TyKind::Ref(mutability, self.expr_ty(expr)));
        let result = self.temp(output);
        self.locals[result].kind = LocalKind::Overloaded { index: true, ty };
        let args = vec![Operand::Move(receiver.into()), index];
        if let (Some(block), Some(bracket)) = (self.current, self.source_map.ops.get(expr)) {
            self.fn_spans.insert(block, bracket.start());
        }
        self.call(
            instance.function,
            instance.args,
            args,
            &result.into(),
            range,
        );
        Place::from(result).deref()
    }

    /// The element of the array or slice at `place` at `index`, after
    /// the check that `index` is within it, at `range`.
    fn index(&mut self, place: Place, index: ExprId, range: TextRange) -> Place {
        let usize = Ty::int(IntTy::Usize);
        let local = self.temp(usize);
        // Only the base of an extended borrow's operand is extended.
        self.extending = false;
        self.lower_into(index, &local.into());
        let len = match self.place_ty(&place).kind() {
            TyKind::Array(_, len) => Operand::Const(Constant::of_ty_const(len, usize)),
            _ => {
                let len = self.temp(usize);
                let rvalue = Rvalue::Len {
                    place: place.clone(),
                    borrows: false,
                };
                self.assign(&len.into(), rvalue, range);
                Operand::Copy(len.into())
            }
        };
        if let Operand::Const(len) = &len
            && let Some(len) = len.int_bits()
            && self
                .assigned_integer(local)
                .is_some_and(|index| index < len)
        {
            return place.index(local);
        }
        let within = self.temp(Ty::BOOL);
        let index = Operand::Copy(local.into());
        self.assign(
            &within.into(),
            Rvalue::BinaryOp(BinOp::Lt, index.clone(), len.clone()),
            range,
        );
        let msg = AssertMessage::BoundsCheck { len, index };
        self.assert(Operand::Copy(within.into()), true, msg, range);
        place.index(local)
    }

    /// The integer constant that the statement just built assigns to
    /// `local`, if it does.
    fn assigned_integer(&self, local: Local) -> Option<u128> {
        let (statements, _) = &self.blocks[self.current?.index()];
        match &statements.last()?.kind {
            StatementKind::Assign(dest, Rvalue::Use(Operand::Const(constant)))
                if *dest == Place::from(local) =>
            {
                constant.int_bits()
            }
            _ => None,
        }
    }

    /// The place `expr` denotes, dereferenced `derefs` times, as an
    /// autoderef (`r.get()`, `r.v`, `r[i]`) or a reborrow (`&*r`) does.
    /// In a closure, that place may be in what the closure captures when
    /// `expr`'s own place is not: `|| r.get()` captures `*r`, not `r`.
    /// Of the dereferences, `overloads` are calls of `Deref::deref` or
    /// `DerefMut::deref_mut`, each of a borrow of the place so far, whose
    /// result is the place dereferenced.
    fn lower_place_deref(
        &mut self,
        expr: ExprId,
        derefs: u32,
        overloads: &[flux_ty::OverloadedDeref],
    ) -> Place {
        // Through references, up to the first overloaded dereference.
        let builtin = overloads.first().map_or(derefs, |o| o.step);
        let mut done = None;
        if builtin > 0
            && !self.upvars.is_empty()
            && let Some((binding, mut proj)) = self.hir_place(expr)
            && self.binding_locals.get(binding).is_none()
        {
            proj.extend((0..builtin).map(|_| flux_ty::CaptureProj::Deref));
            if let Some(place) = self.capture_source(binding, &proj) {
                done = Some(place);
            }
        }
        let (mut place, start) = match done {
            Some(place) => (place, builtin),
            None => (self.lower_place(expr), 0),
        };
        let range = self.range(expr);
        for step in start..derefs {
            place = match overloads.iter().find(|o| o.step == step) {
                Some(o) => self.overloaded_deref(place, *o, range),
                None => {
                    let ty = self.place_ty(&place);
                    place.deref_of(ty)
                }
            };
        }
        place
    }

    /// `*Deref::deref(&place)`, or `*DerefMut::deref_mut(&mut place)`.
    fn overloaded_deref(
        &mut self,
        place: Place,
        o: flux_ty::OverloadedDeref,
        range: TextRange,
    ) -> Place {
        let Some(function) = flux_ty::deref_fn(self.items, o.mutability) else {
            self.bug("an overloaded dereference without `Deref`", range);
            return place.deref();
        };
        let ty = self.place_ty(&place);
        let reference = self.temp(Ty::new(TyKind::Ref(o.mutability, ty)));
        let borrow = Rvalue::Ref {
            raw: false,
            mutability: o.mutability,
            place,
            two_phase: false,
        };
        self.assign(&reference.into(), borrow, range);
        let result = self.temp(Ty::new(TyKind::Ref(o.mutability, o.target)));
        self.locals[result].kind = LocalKind::Overloaded { index: false, ty };
        let args = vec![Operand::Move(reference.into())];
        self.call(function, Ty::list(&[ty]), args, &result.into(), range);
        Place::from(result).deref()
    }

    /// The overloaded dereferences among `expr`'s autoderef.
    fn overloads_of(&self, expr: ExprId) -> Vec<flux_ty::OverloadedDeref> {
        self.types
            .overloaded_derefs
            .get(expr)
            .cloned()
            .unwrap_or_default()
    }

    /// The place `expr` denotes, for a pattern to match: in a closure,
    /// perhaps one that is not captured itself but whose parts are.
    fn pat_place(&mut self, expr: ExprId) -> PatPlace {
        if let Some((binding, proj)) = self.hir_place(expr)
            && self.binding_locals.get(binding).is_none()
            && self.guard_places.get(binding).is_none()
            && self.capture_source(binding, &proj).is_none()
        {
            return PatPlace::Upvar(binding, proj);
        }
        PatPlace::Place(self.lower_place(expr))
    }

    /// `place` as a place here, which a pattern reads or binds.
    fn resolve(&mut self, place: PatPlace, range: TextRange) -> Place {
        match place {
            PatPlace::Place(place) => place,
            PatPlace::Upvar(binding, proj) => match self.capture_source(binding, &proj) {
                Some(place) => place,
                None => {
                    let ty = self.pat_place_ty(&PatPlace::Upvar(binding, proj));
                    self.bug(
                        "a pattern reads a place its closure does not capture",
                        range,
                    );
                    self.temp(ty).into()
                }
            },
        }
    }

    fn is_enum(&self, ty: Ty) -> bool {
        matches!(ty.kind(), TyKind::Adt(adt, _) if self.items.structs[adt.strukt].is_enum())
    }

    fn pat_place_ty(&self, place: &PatPlace) -> Ty {
        match place {
            PatPlace::Place(place) => self.place_ty(place),
            PatPlace::Upvar(binding, proj) => {
                let ty = self.types.binding_types.get(*binding).copied();
                let ty = PlaceTy::from(ty.unwrap_or(Ty::ERROR));
                let ty = proj.iter().fold(ty, |ty, &p| {
                    let elem = match p {
                        flux_ty::CaptureProj::Deref if flux_solve::box_pointee(ty.ty).is_some() => {
                            ProjectionElem::BoxDeref
                        }
                        flux_ty::CaptureProj::Deref => ProjectionElem::Deref,
                        flux_ty::CaptureProj::Field(i) => ProjectionElem::Field(i),
                    };
                    let ty = if matches!(p, flux_ty::CaptureProj::Field(_)) && self.is_enum(ty.ty) {
                        ty.project(ProjectionElem::Downcast(0), &self.typed.sigs)
                    } else {
                        ty
                    };
                    let ty = ty.project(elem, &self.typed.sigs);
                    PlaceTy {
                        ty: self.normalize(ty.ty),
                        ..ty
                    }
                });
                ty.ty
            }
        }
    }

    /// Code that type checking rules out, which MIR building lowers to
    /// `unreachable` and records in [`Body::bugs`]: expected where the
    /// program has errors (bodies are built to check them, or to
    /// evaluate constants, before all errors are known), and a bug in
    /// flux anywhere else, which [`build_file`] reports.
    fn bug(&mut self, what: &'static str, range: TextRange) {
        self.bugs.push((range, what));
        self.terminate(TerminatorKind::Unreachable, range);
    }

    /// Static `id`, as a place: behind a temporary holding its address,
    /// `&T`, or `*mut T` for a `static mut`, as in rustc.
    fn static_place(&mut self, id: flux_hir::ConstId, range: TextRange) -> Place {
        let ty = self.typed.sigs.consts.get(id).copied().unwrap_or(Ty::ERROR);
        let ty = self.normalize(ty);
        let pointer = if self.items.consts[id].is_static_mut() {
            Ty::raw_ptr(Mutability::Mut, ty)
        } else {
            Ty::new(TyKind::Ref(Mutability::Not, ty))
        };
        let temp = self.locals.alloc(LocalDecl {
            ty: pointer,
            kind: LocalKind::Static(id),
        });
        let address = Operand::Const(Constant::Static { id, ty: pointer });
        self.assign(&temp.into(), Rvalue::Use(address), range);
        Place::from(temp).deref()
    }

    /// In a closure's body, the place `expr` denotes if it is in a place
    /// the closure captures.
    fn upvar_place(&self, expr: ExprId) -> Option<Place> {
        if self.upvars.is_empty() {
            return None;
        }
        let (binding, proj) = self.hir_place(expr)?;
        if self.binding_locals.get(binding).is_some() {
            return None;
        }
        self.capture_source(binding, &proj)
    }

    /// The place of binding `binding`, then `proj`, here: in a guard's
    /// scrutinee alias, a local, or in what a closure captures.
    fn capture_source(&self, binding: BindingId, proj: &[flux_ty::CaptureProj]) -> Option<Place> {
        let (mut place, rest) = match self.guard_places.get(binding) {
            Some(place) => (place.clone(), proj),
            None => match self.binding_locals.get(binding) {
                Some(&local) => (Place::from(local), proj),
                None => {
                    let (capture, place) = self
                        .upvars
                        .iter()
                        .find(|(c, _)| c.binding == binding && proj.starts_with(&c.projection))?;
                    (place.clone(), &proj[capture.projection.len()..])
                }
            },
        };
        for &p in rest {
            place = match p {
                flux_ty::CaptureProj::Deref => {
                    let ty = self.place_ty(&place);
                    place.deref_of(ty)
                }
                // Of an enum, a field of its only variant.
                flux_ty::CaptureProj::Field(i) if self.is_enum(self.place_ty(&place)) => {
                    place.downcast(0).field(i)
                }
                flux_ty::CaptureProj::Field(i) => place.field(i),
            };
        }
        Some(place)
    }

    /// The binding `expr` is a place in, and the path to it, if it is a
    /// place expression.
    fn hir_place(&self, expr: ExprId) -> Option<(BindingId, Vec<flux_ty::CaptureProj>)> {
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(binding)) => Some((binding, Vec::new())),
            // Not through an overloaded dereference, which calls code.
            Expr::Field { .. } | Expr::Unary { .. }
                if self.types.overloaded_derefs.get(expr).is_some() =>
            {
                None
            }
            Expr::Field { expr: base, .. } => {
                let (binding, mut proj) = self.hir_place(base)?;
                let derefs = self.types.field_derefs.get(expr).copied().unwrap_or(0);
                proj.extend((0..derefs).map(|_| flux_ty::CaptureProj::Deref));
                proj.push(flux_ty::CaptureProj::Field(self.field_index(expr)));
                Some((binding, proj))
            }
            Expr::Unary {
                op: UnaryOp::Deref,
                operand,
            } => {
                let (binding, mut proj) = self.hir_place(operand)?;
                proj.push(flux_ty::CaptureProj::Deref);
                Some((binding, proj))
            }
            _ => None,
        }
    }

    /// `|..| body`: the closure, from what it captures, each read or
    /// borrowed here.
    fn lower_closure(&mut self, expr: ExprId, dest: &Place, range: TextRange) {
        let Some(info) = self.types.closures.get(expr) else {
            self.bug("a closure without capture analysis", range);
            return;
        };
        let mut operands = Vec::new();
        for capture in info.captures.iter() {
            let Some(place) = self.capture_source(capture.binding, &capture.projection) else {
                self.bug("a capture of a place not found here", range);
                return;
            };
            // Even bindings initialized before the guard (Copy values and
            // references) are immutable until it passes. Deferred bindings
            // may also belong to an enclosing guard.
            let guarded = self.guard_places.get(capture.binding).is_some()
                || self.guard_bindings.contains(&capture.binding);
            let operand = match capture.mode {
                flux_ty::CaptureMode::ByValue => {
                    let operand = self.read(place);
                    if guarded && let Operand::Move(place) = operand {
                        let name = self.body.bindings[capture.binding].name;
                        self.errors.push(flux_hir::Diagnostic::new(
                            capture.range,
                            format!("cannot move out of `{name}` in pattern guard"),
                        ));
                        // As for a direct guard read, leave the scrutinee
                        // initialized after diagnosing the invalid move.
                        Operand::Copy(place)
                    } else {
                        operand
                    }
                }
                mode @ (flux_ty::CaptureMode::ByRef(_) | flux_ty::CaptureMode::Unique) => {
                    let mutability = match mode {
                        flux_ty::CaptureMode::ByRef(m) => m,
                        flux_ty::CaptureMode::Unique => Mutability::Mut,
                        flux_ty::CaptureMode::ByValue => unreachable!(),
                    };
                    let temp = self.temp(capture.upvar_ty());
                    let rvalue = Rvalue::Ref {
                        raw: false,
                        mutability,
                        place,
                        two_phase: false,
                    };
                    self.capture_uses.push(CaptureUse {
                        local: temp,
                        range: capture.range,
                        assigned: capture.assigned,
                        unique: mode == flux_ty::CaptureMode::Unique,
                    });
                    self.assign(&temp.into(), rvalue, range);
                    Operand::Move(temp.into())
                }
            };
            operands.push(operand);
        }
        self.assign(
            dest,
            Rvalue::Aggregate(AggregateKind::Closure, operands),
            range,
        );
    }

    /// A method's receiver, or the value a call of a value calls,
    /// dereferenced and borrowed or moved as type checking said, in a
    /// temporary, so that errors about it point at it.
    fn adjusted_receiver(
        &mut self,
        call: ExprId,
        receiver: ExprId,
        method: flux_ty::Method,
    ) -> Operand {
        let receiver_range = self.range(receiver);
        let overloads = self.overloads_of(call);
        // Autoref borrows the receiver's allocation just as an explicit
        // `&literal` does. Promote only the pure receiver, never the method
        // call, a local place, or a value reached through overloaded Deref.
        let promoted = if method.derefs == 0
            && overloads.is_empty()
            && !is_place(self.body, self.types, receiver)
        {
            match method.autoref {
                Some(Mutability::Not) => self.promoted_const_place(receiver),
                Some(Mutability::Mut) => self.promoted_literal_place(receiver, Mutability::Mut),
                None => None,
            }
        } else {
            None
        };
        let place =
            promoted.unwrap_or_else(|| self.lower_place_deref(receiver, method.derefs, &overloads));
        let ty = match method.autoref {
            Some(m) => Ty::new(TyKind::Ref(m, self.place_ty(&place))),
            None => self.place_ty(&place),
        };
        let temp = self.temp(ty);
        // A receiver taken by value is moved in now, so it is
        // dropped if an argument leaves first.
        if method.autoref.is_none() && self.needs_drop(ty) {
            self.drop_operand(temp, receiver_range);
        }
        // rustc's two-phase borrows are for autoref alone, not unsizing:
        // `arr.swap(0, arr.len() - 1)` is E0502.
        let rvalue = match method.autoref {
            Some(mutability) => Rvalue::Ref {
                raw: false,
                mutability,
                place,
                two_phase: mutability == Mutability::Mut && !method.unsize,
            },
            None => Rvalue::Use(self.read(place)),
        };
        self.assign(&temp.into(), rvalue, receiver_range);
        // `arr.iter()`: the reference to the array, as one to a slice.
        if method.unsize
            && let TyKind::Ref(m, pointee) = ty.kind()
            && let TyKind::Array(elem, _) = pointee.kind()
        {
            let slice = Ty::new(TyKind::Ref(m, Ty::new(TyKind::Slice(elem))));
            let unsized_ = self.temp(slice);
            let operand = self.read(temp.into());
            self.assign(
                &unsized_.into(),
                Rvalue::Unsize(operand, slice),
                receiver_range,
            );
            return self.read(unsized_.into());
        }
        self.read(temp.into())
    }

    /// `ty` with its associated types normalized by the bounds in scope.
    fn normalize(&self, ty: Ty) -> Ty {
        let unsized_params = self.unsized_params();
        flux_solve::traits::normalize_with_memberships_in(
            self.items,
            &self.typed.sigs,
            &self.projections,
            &self.env,
            &unsized_params,
            ty,
        )
    }

    fn field_index(&self, expr: ExprId) -> u32 {
        self.types.field_indices.get(expr).copied().unwrap_or(0)
    }

    /// The index of field `name` of `strukt`, or of its variant `variant`.
    fn struct_field(&self, strukt: StructId, variant: u32, name: Symbol) -> u32 {
        self.items.structs[strukt]
            .variant(variant)
            .field(name)
            .map_or(0, |(i, _)| i as u32)
    }

    /// The aggregate that builds `strukt`, or its variant `variant`.
    fn aggregate(&self, strukt: StructId, variant: u32) -> AggregateKind {
        if self.items.structs[strukt].is_enum() {
            AggregateKind::Variant(strukt, variant)
        } else {
            AggregateKind::Struct(strukt)
        }
    }

    fn float_literal(&self, text: Symbol, expr: ExprId) -> Constant {
        self.promoted_float(text, self.expr_ty(expr))
    }

    fn constant(&mut self, literal: &Literal, expr: ExprId) -> Constant {
        match (literal, self.expr_ty(expr).as_int()) {
            (Literal::Float { text, .. }, _) => self.float_literal(*text, expr),
            (Literal::Int { value, .. }, Some(ty)) => Constant::int(*value as i128, ty),
            (Literal::Bool(value), _) => Constant::Bool(*value),
            (Literal::Char(c), _) => Constant::Char(*c),
            // A string's text and a byte string's bytes are promoted, as
            // rustc keeps them in static memory.
            (Literal::Str(_) | Literal::ByteStr(_), _) => {
                let value = text_value(literal).expect("a string literal");
                let index = self.promoted.len() as u32;
                self.promoted.push(value);
                Constant::Promoted {
                    index,
                    ty: self.expr_ty(expr),
                }
            }
            (Literal::CStr(bytes), _) => {
                self.c_strings.push(bytes.clone());
                Constant::CStr(self.c_strings.len() as u32 - 1)
            }
            _ => Constant::Unit,
        }
    }
}

/// The bytes of a string or byte string literal, as the value of the
/// `str` or array they are: an aggregate of `u8`s.
fn comparison_binop(op: CmpOp) -> BinOp {
    match op {
        CmpOp::Eq => BinOp::Eq,
        CmpOp::Ne => BinOp::Ne,
        CmpOp::Lt => BinOp::Lt,
        CmpOp::Le => BinOp::Le,
        CmpOp::Gt => BinOp::Gt,
        CmpOp::Ge => BinOp::Ge,
    }
}

fn arithmetic_binop(op: ArithOp) -> BinOp {
    match op {
        ArithOp::Add => BinOp::Add,
        ArithOp::Sub => BinOp::Sub,
        ArithOp::Mul => BinOp::Mul,
        ArithOp::Div => BinOp::Div,
        ArithOp::Rem => BinOp::Rem,
        ArithOp::Shl => BinOp::Shl,
        ArithOp::Shr => BinOp::Shr,
        ArithOp::BitXor => BinOp::BitXor,
        ArithOp::BitOr => BinOp::BitOr,
        ArithOp::BitAnd => BinOp::BitAnd,
    }
}

fn text_value(literal: &Literal) -> Option<crate::eval::Value> {
    let bytes: &[u8] = match literal {
        Literal::Str(text) => text.as_bytes(),
        Literal::ByteStr(bytes) => bytes,
        _ => return None,
    };
    let byte = |b: &u8| crate::eval::Value::Int {
        bits: u128::from(*b),
        ty: IntTy::U8,
    };
    Some(crate::eval::Value::Aggregate(
        bytes.iter().map(byte).collect(),
    ))
}

fn closure_types(typed: &TypedFile, owner: ClosureOwner) -> &InferenceResult {
    match owner {
        ClosureOwner::Function(f) => &typed.bodies[f],
        ClosureOwner::Const(c) => &typed.consts[c],
    }
}

fn closure_body(hir: &Hir, owner: ClosureOwner) -> (&flux_hir::Body, &flux_hir::BodySourceMap) {
    let (body, map) = match owner {
        ClosureOwner::Function(f) => hir.body(f),
        ClosureOwner::Const(c) => hir.const_body(c),
    }
    .expect("closures are in item bodies");
    (body, map)
}

fn closure_loc(hir: &Hir, owner: ClosureOwner) -> flux_hir::ItemLoc {
    match owner {
        ClosureOwner::Function(f) => hir.items.functions[f].loc,
        ClosureOwner::Const(c) => hir.items.consts[c].loc,
    }
}

fn closure_projections(
    hir: &Hir,
    typed: &TypedFile,
    owner: ClosureOwner,
) -> Vec<flux_ty::Projection> {
    match owner {
        ClosureOwner::Function(f) => flux_solve::traits::projections_of(&hir.items, &typed.sigs, f),
        ClosureOwner::Const(c) => flux_solve::traits::owner_projections(
            &hir.items,
            &typed.sigs,
            hir.items.consts[c].owner,
        ),
    }
}

fn closure_unsized_parameters(hir: &Hir, owner: ClosureOwner) -> Vec<bool> {
    match owner {
        ClosureOwner::Function(f) => {
            let data = &hir.items.functions[f];
            flux_solve::unsized_params(&hir.items, data.owner, &data.generics)
        }
        ClosureOwner::Const(c) => flux_solve::unsized_params(
            &hir.items,
            hir.items.consts[c].owner,
            &flux_hir::Generics::default(),
        ),
    }
}
