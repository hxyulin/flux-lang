//! Inlining of the built-in libraries' small functions into each other.
//!
//! A debug build compiles every library instance it needs as written, with
//! no optimization, so each `Vec::push` would run about a dozen calls of
//! accessors. rustc's precompiled libraries hold MIR that went through its
//! inliner. flux's staged suite holds both forms of each function that
//! [`inline_library`] changes: as written, for optimized builds, and with
//! the small functions inlined, for the others.
//! Optimized builds need the first form, since keel's inliner goes by the
//! size of a function and would leave the larger ones as calls.
//!
//! Functions are handled callees first, so a body is flat before it is
//! copied. What a body does stays the same, with these conditions:
//!
//! - A trait method's call is inlined only where the types in the generic
//!   body already select its `impl`.
//! - `#[inline(never)]`, `#[cold]` and intrinsic functions stay calls, as
//!   do the functions the compiler looks up by `#[lang]` name, whose calls
//!   code generation and constant evaluation recognize.
//! - Inlined code takes the source position of the call it replaces. That
//!   is what `#[track_caller]` reports, so such a function can be inlined
//!   anywhere, and one that reports a position of its own cannot be
//!   inlined into a `#[track_caller]` function.
//! - Constant evaluation, which reports errors at positions inside the
//!   functions it runs and decides by function whether overflow is one,
//!   always runs them as written.

use std::borrow::Cow;
use std::rc::Rc;

use flux_hir::{FunctionId, InlineHint, ItemTree, Owner};
use flux_solve::traits::{RigidSolver, elaborate, normalize, predicates_of, projections_of};
use flux_ty::{ClosureOwner, GenericArgs, Instance, Signatures, Ty, TyKind};
use flux_ty::{Predicate, Projection, TraitRef};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    BasicBlock, Body, Constant, FileMir, Local, LocalDecl, Operand, Place, Rvalue, Statement,
    StatementKind, Terminator, TerminatorKind, UnwindAction, comparison, simplify, visit,
};

/// The sizes up to which functions are inlined, in the units of
/// [`Rules::cost`].
#[derive(Debug, Clone, Copy)]
struct Limits {
    plain: u32,
    /// With `#[inline]`.
    hinted: u32,
    /// With `#[inline(always)]`.
    always: u32,
    /// What one body may take in, altogether.
    growth: u32,
}

/// Within the libraries, whose bodies are inlined once for all programs.
const LIBRARY: Limits = Limits {
    plain: 24,
    hinted: 48,
    always: 200,
    growth: 600,
};

/// Into an instance about to be lowered, where the copy must not cost more
/// to compile than the call it replaces.
const INSTANCE: Limits = Limits {
    plain: 10,
    hinted: 14,
    always: 40,
    growth: 300,
};

/// Into a comparison, if that leaves no call in it.
const COMPARISON: Limits = Limits {
    plain: 160,
    hinted: 160,
    always: 160,
    growth: 600,
};

/// What [`inline_library`] did.
#[derive(Debug, Default, Clone, Copy)]
pub struct Inlined {
    /// Calls replaced by the code of the function they called.
    pub calls: usize,
    /// Bodies left as they were since the result was ill-typed.
    pub rejected: usize,
}

/// A function whose calls can be replaced by its body.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    cost: u32,
    /// It reports a source position of its own.
    positioned: bool,
    track_caller: bool,
}

impl Candidate {
    /// Whether its code means the same in a caller that is `#[track_caller]`
    /// or not.
    fn allowed_in(self, track_caller: bool) -> bool {
        !track_caller || !self.positioned || self.track_caller
    }
}

/// The functions of the checked libraries in `mir`, with the small ones
/// inlined into each other. Their closures stay as they are.
pub fn inline_library(items: &ItemTree, sigs: &Signatures, mir: &FileMir) -> (FileMir, Inlined) {
    let mut result = FileMir {
        panic_strategy: mir.panic_strategy,
        bodies: mir.bodies.clone(),
        closures: mir.closures.clone(),
        ..FileMir::default()
    };
    let mut inliner = Inliner {
        sigs,
        rules: Rules::new(items),
        candidates: vec![None; items.functions.len()],
        done: Inlined::default(),
    };
    for id in inliner.callees_first(mir) {
        if let Some(body) = inliner.inlined(&result, id) {
            result.bodies.insert(id, body);
        }
        inliner.candidates[id.index()] =
            (result.bodies.get(id)).and_then(|body| inliner.rules.candidate(id, body, LIBRARY));
    }
    (result, inliner.done)
}

/// The trait methods that some `impl` marks `#[track_caller]`, as may the
/// trait itself.
fn positioned_methods(items: &ItemTree) -> FxHashSet<FunctionId> {
    let mut found = FxHashSet::default();
    for (id, function) in items.functions.iter().filter(|(_, f)| f.track_caller) {
        found.insert(id);
        if let Some(Owner::Impl(block)) = function.owner
            && let Some(trait_) = items.impls[block].trait_
        {
            found.extend(items.traits[trait_].function(items, function.name));
        }
    }
    found
}

/// Which functions can be inlined.
struct Rules<'a> {
    items: &'a ItemTree,
    /// Closures, and functions whose types name one, can be inlined. Their
    /// bodies are found through the function they are written in, so what
    /// they call is only known once everything is collected.
    closures: bool,
    /// The functions the compiler looks up by name.
    named: FxHashSet<FunctionId>,
    /// The functions that may take the position they are called from.
    positioned_methods: FxHashSet<FunctionId>,
}

struct Inliner<'a> {
    sigs: &'a Signatures,
    rules: Rules<'a>,
    /// By function, those already handled that can be inlined.
    candidates: Vec<Option<Candidate>>,
    done: Inlined,
}

impl<'a> Rules<'a> {
    fn new(items: &'a ItemTree) -> Self {
        Rules {
            items,
            closures: false,
            named: items
                .lang_fns
                .values()
                .copied()
                .chain(items.panic_fn)
                .collect(),
            positioned_methods: positioned_methods(items),
        }
    }

    /// Whether and at what cost calls of function `id` can be replaced by
    /// `body`, its finished one.
    fn candidate(&self, id: FunctionId, body: &Body, limits: Limits) -> Option<Candidate> {
        let function = &self.items.functions[id];
        let limit = match function.inline {
            Some(InlineHint::Never) => return None,
            Some(InlineHint::Always) => limits.always,
            Some(InlineHint::Hint) => limits.hinted,
            None => limits.plain,
        };
        if function.is_extern
            || function.abi.is_c()
            || function.intrinsic.is_some()
            || function.is_naked
            || function.is_variadic
            || function.is_async
            || function.cold
            || function.link_name.is_some()
            || function.link_section.is_some()
            || function.target_features.is_some()
            || !function.legacy_const_generics.is_empty()
            || self.named.contains(&id)
            || !body.inline_constants.is_empty()
            || body.blocks.is_empty()
            || body.locals[Body::RETURN].ty == Ty::NEVER
            || !self.closures
                && (body.upvars.is_some() || body.locals.values().any(|l| has_closure(l.ty)))
        {
            return None;
        }
        let mut positioned = false;
        for data in body.blocks.values() {
            match data.terminator.kind {
                TerminatorKind::Assert { .. } => positioned = true,
                TerminatorKind::Call { func, .. } => {
                    if let Some(intrinsic) = self.items.functions[func].intrinsic
                        && (intrinsic.is_coroutine()
                            || intrinsic == flux_hir::Intrinsic::CallerLocation
                                && !function.track_caller)
                    {
                        return None;
                    }
                    positioned |= self.positioned_methods.contains(&func);
                }
                _ => {}
            }
        }
        let cost = self.cost(body);
        (cost <= limit).then_some(Candidate {
            cost,
            positioned,
            track_caller: function.track_caller,
        })
    }

    /// About how much code `body` becomes, with a plain statement as the
    /// unit. Code that only runs while unwinding counts half.
    fn cost(&self, body: &Body) -> u32 {
        let mut normal = vec![false; body.blocks.len()];
        let mut pending = vec![Body::entry()];
        while let Some(block) = pending.pop() {
            if !std::mem::replace(&mut normal[block.index()], true) {
                pending.extend(body.blocks[block].terminator.kind.successors());
            }
        }
        let cost = |data: &crate::BasicBlockData| -> u32 {
            let statements = data
                .statements
                .iter()
                .map(|statement| match &statement.kind {
                    StatementKind::Assign(_, Rvalue::InlineAsm { .. }) => 4,
                    StatementKind::Assign(_, Rvalue::Aggregate(_, fields)) => {
                        1 + fields.len() as u32 / 4
                    }
                    StatementKind::Assign(..) => 1,
                    StatementKind::StorageDead(_) | StatementKind::PlaceMention(_) => 0,
                });
            let terminator = match &data.terminator.kind {
                TerminatorKind::Call { target: None, .. } => 2,
                TerminatorKind::Call { func, args, .. } => {
                    match self.items.functions[*func].intrinsic {
                        Some(intrinsic) if intrinsic.name() != "drop_in_place" => 1,
                        _ => 4 + args.len() as u32,
                    }
                }
                TerminatorKind::CallIndirect { args, .. } => 4 + args.len() as u32,
                TerminatorKind::Drop { .. } => 5,
                TerminatorKind::Assert { .. } => 3,
                TerminatorKind::SwitchInt { targets, .. } => 1 + targets.len() as u32,
                TerminatorKind::Goto(_) => 1,
                TerminatorKind::Return
                | TerminatorKind::UnwindResume
                | TerminatorKind::UnwindTerminate
                | TerminatorKind::Unreachable => 0,
            };
            statements.sum::<u32>() + terminator
        };
        let mut total = [0, 0];
        for (block, data) in body.blocks.iter() {
            total[usize::from(!normal[block.index()])] += cost(data);
        }
        total[0] + total[1] / 2
    }

    fn is_coroutine(&self, body: &Body) -> bool {
        body.blocks.values().any(|data| {
            matches!(data.terminator.kind, TerminatorKind::Call { func, .. }
                if self.items.functions[func].intrinsic.is_some_and(|i| i.is_coroutine()))
        })
    }

    /// Whether `body` of `id` can take in other functions.
    fn accepts(&self, id: FunctionId, body: &Body) -> bool {
        let function = &self.items.functions[id];
        !function.is_async && !function.is_naked && !self.is_coroutine(body)
    }
}

/// What holds in a generic function, for resolving what it calls.
struct Caller {
    memberships: Vec<Predicate>,
    projections: Vec<Projection>,
    unsized_params: Vec<bool>,
}

impl Caller {
    fn new(items: &ItemTree, sigs: &Signatures, id: FunctionId) -> Caller {
        let function = &items.functions[id];
        Caller {
            memberships: elaborate(sigs, &predicates_of(items, sigs, id)),
            projections: projections_of(items, sigs, id),
            unsized_params: flux_solve::unsized_params(items, function.owner, &function.generics),
        }
    }

    fn solver<'a>(&'a self, items: &'a ItemTree, sigs: &'a Signatures) -> RigidSolver<'a> {
        RigidSolver::new(
            items,
            sigs,
            &self.memberships,
            &self.projections,
            &self.unsized_params,
        )
    }
}

impl Inliner<'_> {
    /// The functions with bodies, each after those it calls except where
    /// calls form a cycle.
    fn callees_first(&self, mir: &FileMir) -> Vec<FunctionId> {
        let mut order = Vec::new();
        let mut seen = vec![false; self.rules.items.functions.len()];
        for (root, _) in self.rules.items.functions.iter() {
            // Each entry is a function and the callees still to visit.
            let mut stack: Vec<(FunctionId, Vec<FunctionId>)> = Vec::new();
            let enter = |id: FunctionId, stack: &mut Vec<_>, seen: &mut [bool]| {
                if !std::mem::replace(&mut seen[id.index()], true)
                    && let Some(body) = mir.bodies.get(id)
                {
                    stack.push((id, self.callees(id, body)));
                }
            };
            enter(root, &mut stack, &mut seen);
            while let Some((id, callees)) = stack.last_mut() {
                match callees.pop() {
                    Some(callee) => enter(callee, &mut stack, &mut seen),
                    None => {
                        order.push(*id);
                        stack.pop();
                    }
                }
            }
        }
        order
    }

    /// The functions `body`, `id`'s, is known to call.
    fn callees(&self, id: FunctionId, body: &Body) -> Vec<FunctionId> {
        let caller = Caller::new(self.rules.items, self.sigs, id);
        let solver = caller.solver(self.rules.items, self.sigs);
        let called = body.blocks.values().filter_map(|data| {
            let TerminatorKind::Call {
                func, generic_args, ..
            } = data.terminator.kind
            else {
                return None;
            };
            self.resolve(&caller, &solver, func, generic_args)
        });
        called.map(|instance| instance.function).collect()
    }

    /// The function a call runs whatever the types of the generic body
    /// turn out to be. An `impl` must be proved to apply: another one can
    /// be behind a bound such as `Box<T>: Default`.
    fn resolve(
        &self,
        caller: &Caller,
        solver: &RigidSolver<'_>,
        function: FunctionId,
        args: GenericArgs,
    ) -> Option<Instance> {
        let data = &self.rules.items.functions[function];
        if data.intrinsic.is_some() {
            return None;
        }
        let Some(Owner::Trait(trait_)) = data.owner else {
            return Some(Instance { function, args });
        };
        let args: Vec<Ty> = (args.iter())
            .map(|&ty| normalize(self.rules.items, self.sigs, &caller.projections, ty))
            .collect();
        let count = 1 + self.rules.items.traits[trait_].generics.len();
        let (header, own) = args.split_at_checked(count)?;
        if header.iter().any(|ty| ty.has_aliases_or_opaques())
            // Objects dispatch through their vtables, and the compiler
            // supplies the methods of callable values.
            || header[0].is_dyn()
            || matches!(
                header[0].kind(),
                TyKind::FnDef(_) | TyKind::FnPtr(_) | TyKind::Closure(..) | TyKind::Param(..)
            )
            || crate::fn_method_kind(self.rules.items, function).is_some()
        {
            return None;
        }
        let goal = Predicate {
            self_ty: header[0],
            trait_ref: TraitRef {
                trait_,
                name: self.rules.items.traits[trait_].name,
                args: Ty::list(&header[1..]),
            },
        };
        let (block, mut args) = solver.select_impl(goal)?;
        let method = (self.rules.items.impls[block].functions.iter().copied())
            .find(|&f| self.rules.items.functions[f].name == data.name);
        let instance = match method {
            Some(function) => {
                args.extend_from_slice(own);
                Instance {
                    function,
                    args: Ty::list(&args),
                }
            }
            None => {
                let args: Vec<Ty> = header.iter().chain(own).copied().collect();
                Instance {
                    function,
                    args: Ty::list(&args),
                }
            }
        };
        (!crate::mono::is_builtin_shim(self.rules.items, instance)).then_some(instance)
    }

    /// The body of `id` with the small functions it calls inlined, if that
    /// changes it.
    fn inlined(&mut self, mir: &FileMir, id: FunctionId) -> Option<Body> {
        let body = mir.bodies.get(id)?;
        if !self.rules.accepts(id, body) {
            return None;
        }
        let mut result = body.clone();
        let calls = self.inline_calls(mir, id, &mut result);
        simplify::simplify(self.sigs, &mut result);
        simplify::remove_unused_locals(&mut result);
        if result.blocks.values().eq(body.blocks.values()) {
            return None;
        }
        let owner = ClosureOwner::Function(id);
        let errors =
            crate::validate::validate_owner_body(self.rules.items, self.sigs, owner, &result);
        if !errors.is_empty() {
            self.done.rejected += 1;
            return None;
        }
        self.done.calls += calls;
        Some(result)
    }

    /// Replaces calls in `body`, and in what replaces them, until those
    /// left are too large. How many it replaced.
    fn inline_calls(&self, mir: &FileMir, owner: FunctionId, body: &mut Body) -> usize {
        let caller = Caller::new(self.rules.items, self.sigs, owner);
        let solver = caller.solver(self.rules.items, self.sigs);
        let track_caller = self.rules.items.functions[owner].track_caller;
        let mut usage = simplify::Locals::of(body);
        let mut calls = 0;
        let mut grown = 0;
        // Each block with a call, after the functions it was inlined from.
        let mut pending: Vec<(BasicBlock, Vec<FunctionId>)> = (body.blocks.iter().rev())
            .filter(|(_, data)| matches!(data.terminator.kind, TerminatorKind::Call { .. }))
            .map(|(block, _)| (block, vec![owner]))
            .collect();
        while let Some((block, from)) = pending.pop() {
            let TerminatorKind::Call {
                func, generic_args, ..
            } = body.blocks[block].terminator.kind
            else {
                continue;
            };
            let Some(instance) = self.resolve(&caller, &solver, func, generic_args) else {
                continue;
            };
            let Some(candidate) = self.candidates[instance.function.index()] else {
                continue;
            };
            if from.contains(&instance.function)
                || grown + candidate.cost > LIBRARY.growth
                || !candidate.allowed_in(track_caller)
            {
                continue;
            }
            let Some(callee) = mir.bodies.get(instance.function) else {
                continue;
            };
            let callee = crate::mono::map_body_types(
                callee,
                &|ty| {
                    normalize(
                        self.rules.items,
                        self.sigs,
                        &caller.projections,
                        ty.subst(instance.args),
                    )
                },
                &|instance| instance,
            );
            let added = splice(body, &mut usage, block, callee);
            calls += 1;
            grown += candidate.cost;
            let mut from = from;
            from.push(instance.function);
            for block in added.rev().map(BasicBlock::from_raw) {
                if matches!(
                    body.blocks[block].terminator.kind,
                    TerminatorKind::Call { .. }
                ) {
                    pending.push((block, from.clone()));
                }
            }
        }
        calls
    }
}

/// Inlines small library functions into instances as code generation
/// lowers them without optimization.
///
/// With the types known, more calls resolve than in [`inline_library`]. The
/// program's own functions are never inlined, and neither are library
/// functions that report a source position, whose panics would name the
/// program's code instead.
pub struct InstanceInliner<'a> {
    limits: Limits,
    /// The result is only used if it calls nothing, so it doesn't matter
    /// which position a callee would report, and functions of other crates
    /// than the libraries are inlined too if [`is_interface`] holds.
    flattens: bool,
    hir: &'a flux_hir::Hir,
    sigs: &'a Signatures,
    mir: &'a FileMir,
    rules: Rules<'a>,
    /// What each library instance is replaced by, if it is small.
    bodies: FxHashMap<Instance, Option<Rc<(Candidate, Body)>>>,
}

impl<'a> InstanceInliner<'a> {
    pub fn new(hir: &'a flux_hir::Hir, sigs: &'a Signatures, mir: &'a FileMir) -> Self {
        InstanceInliner {
            limits: INSTANCE,
            flattens: false,
            hir,
            sigs,
            mir,
            rules: Rules::new(&hir.items),
            bodies: FxHashMap::default(),
        }
    }

    /// For [`InstanceInliner::comparison`].
    pub fn for_comparisons(hir: &'a flux_hir::Hir, sigs: &'a Signatures, mir: &'a FileMir) -> Self {
        let mut inliner = InstanceInliner::new(hir, sigs, mir);
        inliner.limits = COMPARISON;
        inliner.flattens = true;
        inliner.rules.closures = true;
        inliner
    }

    /// `body`, of `instance`, in a form that keel can compile without
    /// branches, if it only compares what its reference parameters refer to;
    /// `resolve` finds the function a call runs.
    pub fn comparison<'b>(
        &mut self,
        instance: Instance,
        body: Cow<'b, Body>,
        resolve: &mut dyn FnMut(Instance) -> Instance,
    ) -> Cow<'b, Body> {
        let items = &self.hir.items;
        if !comparison::may_compare(items, &body) || !comparison::may_flatten(&body) {
            return body;
        }
        let Some(flat) = self.inline_calls(instance, Cow::Borrowed(&*body), resolve) else {
            return body;
        };
        let mut flat = flat.into_owned();
        simplify::simplify(self.sigs, &mut flat);
        if !comparison::flatten(items, self.sigs, &self.mir.discriminants, &mut flat) {
            return body;
        }
        Cow::Owned(flat)
    }

    /// The body of library function `instance`, if it is small.
    fn small(&mut self, instance: Instance) -> Option<Rc<(Candidate, Body)>> {
        if let Some(found) = self.bodies.get(&instance) {
            return found.clone();
        }
        let found = self.prepare(instance).map(Rc::new);
        self.bodies.insert(instance, found.clone());
        found
    }

    /// Whether a caller can get the body of `instance` instead of a call. The
    /// caller then needs everything that this body calls, also if another
    /// object defines `instance`.
    pub fn may_inline(&mut self, instance: Instance) -> bool {
        self.small(instance).is_some()
    }

    fn prepare(&self, instance: Instance) -> Option<(Candidate, Body)> {
        let items = &self.hir.items;
        let library = instance.function.index() < items.core.functions as usize;
        if !(library || self.flattens && is_interface(items, instance))
            || crate::vtable::virtual_call(items, instance).is_some()
            || crate::mono::is_builtin_shim(items, instance)
        {
            return None;
        }
        // Loads the body, so that the answer is the same whenever it is asked.
        (self.mir)
            .function_body(items, self.sigs, instance.function)
            .ok()?;
        let (template, _) = self.mir.instance_body(items, instance)?;
        // Types can decide tests in the body, which shrinks it.
        let doubled = Limits {
            plain: 2 * self.limits.plain,
            hinted: 2 * self.limits.hinted,
            always: 2 * self.limits.always,
            growth: self.limits.growth,
        };
        self.rules.candidate(instance.function, template, doubled)?;
        let mut body = crate::mono::body_of(self.hir, self.sigs, self.mir, instance).into_owned();
        simplify::simplify(self.sigs, &mut body);
        simplify::remove_unused_locals(&mut body);
        if self.flattens && !comparison::may_flatten(&body) {
            return None;
        }
        let candidate = self
            .rules
            .candidate(instance.function, &body, self.limits)?;
        (self.flattens || !candidate.positioned || candidate.track_caller)
            .then_some((candidate, body))
    }

    /// `body`, of `instance`, with the small library functions it calls
    /// inlined; `resolve` finds the function a call runs.
    pub fn inline<'b>(
        &mut self,
        instance: Instance,
        body: Cow<'b, Body>,
        resolve: &mut dyn FnMut(Instance) -> Instance,
    ) -> Cow<'b, Body> {
        self.inline_calls(instance, body, resolve)
            .expect("only a comparison needs every call inlined")
    }

    /// For [`InstanceInliner::inline`]. `None` if a comparison would be left
    /// with a call.
    fn inline_calls<'b>(
        &mut self,
        instance: Instance,
        body: Cow<'b, Body>,
        resolve: &mut dyn FnMut(Instance) -> Instance,
    ) -> Option<Cow<'b, Body>> {
        let function = &self.hir.items.functions[instance.function];
        if !self.rules.accepts(instance.function, &body) {
            return Some(body);
        }
        let track_caller = function.track_caller && body.upvars.is_none();
        let is_call = |data: &crate::BasicBlockData| {
            matches!(data.terminator.kind, TerminatorKind::Call { .. })
        };
        let mut pending: Vec<(BasicBlock, Vec<Instance>)> = (body.blocks.iter().rev())
            .filter(|(_, data)| is_call(data))
            .map(|(block, _)| (block, vec![instance]))
            .collect();
        let mut body = body;
        let mut usage = None;
        let mut grown = 0;
        while let Some((block, mut from)) = pending.pop() {
            let TerminatorKind::Call {
                func, generic_args, ..
            } = body.blocks[block].terminator.kind
            else {
                continue;
            };
            if self.hir.items.functions[func].intrinsic.is_some() {
                if self.flattens {
                    return None;
                }
                continue;
            }
            let callee = resolve(Instance {
                function: func,
                args: generic_args,
            });
            // Every closure is called through the same functions.
            let is_closure = |called: Instance| {
                (called.args.first()).is_some_and(|ty| matches!(ty.kind(), TyKind::Closure(..)))
            };
            if from.iter().any(|&called| {
                called.function == callee.function
                    && (called.args == callee.args || !is_closure(callee))
            }) {
                if self.flattens {
                    return None;
                }
                continue;
            }
            let Some(found) = self.small(callee) else {
                if self.flattens {
                    return None;
                }
                continue;
            };
            let (candidate, small) = &*found;
            let allowed = self.flattens || candidate.allowed_in(track_caller);
            if grown + candidate.cost > self.limits.growth || !allowed {
                if self.flattens {
                    return None;
                }
                continue;
            }
            grown += candidate.cost.max(1);
            let body = body.to_mut();
            let usage = usage.get_or_insert_with(|| simplify::Locals::of(body));
            let added = splice(body, usage, block, small.clone());
            from.push(callee);
            for block in added.rev().map(BasicBlock::from_raw) {
                if is_call(&body.blocks[block]) {
                    pending.push((block, from.clone()));
                }
            }
        }
        if grown > 0 {
            let body = body.to_mut();
            simplify::simplify(self.sigs, body);
            simplify::remove_unused_locals(body);
        }
        Some(body)
    }
}

/// Whether the interface of its crate covers the body of `instance`. An edit
/// of any other body can leave the instances that call it as they were, so
/// nothing of it may end up in them.
fn is_interface(items: &ItemTree, instance: Instance) -> bool {
    let function = &items.functions[instance.function];
    !instance.args.is_empty()
        || function.derived.is_some()
        || matches!(function.inline, Some(InlineHint::Hint | InlineHint::Always))
}

/// Whether `ty` names a closure. A closure's body is found through the
/// function it is written in, which has to stay a callee.
fn has_closure(ty: Ty) -> bool {
    matches!(ty.kind(), TyKind::Closure(..)) || ty.children().any(has_closure)
}

/// Replaces the call that ends `block` by `callee`, whose types are in the
/// caller's terms. The indices of the blocks added.
///
/// `usage` is how `body` uses its locals, before and after.
fn splice(
    body: &mut Body,
    usage: &mut simplify::Locals,
    block: BasicBlock,
    mut callee: Body,
) -> std::ops::Range<u32> {
    let first = body.blocks.len() as u32;
    let terminator = &mut body.blocks[block].terminator;
    let range = terminator.range;
    let goto = Terminator {
        kind: TerminatorKind::Goto(BasicBlock::from_raw(first)),
        unwind: UnwindAction::Unreachable,
        range,
    };
    let mut call = std::mem::replace(terminator, goto);
    let TerminatorKind::Call { args, dest, .. } = &call.kind else {
        unreachable!("the block ends in a call");
    };
    let span = body.fn_spans.remove(&block);

    // Where each of its locals is in the caller. A temporary made for the
    // call serves as the parameter or the result itself.
    let mut names: Vec<Option<Local>> = vec![None; callee.locals.len()];
    for (param, arg) in callee.params().zip(args) {
        if let Operand::Move(place) = arg
            && place.projection.is_empty()
            && usage.is_single_use(place.local)
            && body.locals[place.local].ty == callee.locals[param].ty
        {
            names[param.index()] = Some(place.local);
        }
    }
    let direct = dest.projection.is_empty()
        && !usage.changes[dest.local.index()]
        && !names.contains(&Some(dest.local))
        && (dest.local == Body::RETURN || usage.definitions[dest.local.index()] == 1)
        && body.locals[dest.local].ty == callee.locals[Body::RETURN].ty;
    if direct {
        names[Body::RETURN.index()] = Some(dest.local);
    }
    usage.remove(&mut call);
    let unwind = call.unwind;
    let TerminatorKind::Call {
        args, dest, target, ..
    } = call.kind
    else {
        unreachable!("the block ends in a call");
    };
    let names: Vec<Local> = (callee.locals.values().zip(names))
        .map(|(local, name)| {
            name.unwrap_or_else(|| {
                body.locals.alloc(LocalDecl {
                    ty: local.ty,
                    kind: simplify::inlined_kind(local.kind),
                })
            })
        })
        .collect();
    usage.grow(body.locals.len());
    for (param, arg) in callee.params().zip(args) {
        let param = names[param.index()];
        if !matches!(&arg, Operand::Move(place) if *place == Place::from(param)) {
            let mut assign = Statement {
                kind: StatementKind::Assign(param.into(), Rvalue::Use(arg)),
                range,
            };
            usage.add_statement(&mut assign);
            body.blocks[block].statements.push(assign);
        }
    }

    let promoted = body.promoted.len() as u32;
    body.promoted.append(&mut callee.promoted);
    let c_strings = body.c_strings.len() as u32;
    body.c_strings.append(&mut callee.c_strings);
    let result = names[Body::RETURN.index()];
    for mut data in callee.blocks.into_values() {
        visit::rename_locals(&mut data, &|local| names[local.index()]);
        visit::rename_targets(&mut data.terminator, &|target| {
            BasicBlock::from_raw(first + target.index() as u32)
        });
        let constant = &mut |operand: &mut Operand| match operand {
            Operand::Const(Constant::Promoted { index, .. }) => *index += promoted,
            Operand::Const(Constant::CStr(index)) => *index += c_strings,
            _ => {}
        };
        for statement in &mut data.statements {
            statement.range = range;
            if let StatementKind::Assign(_, rvalue) = &mut statement.kind {
                rvalue.operands_mut().for_each(&mut *constant);
            }
        }
        let terminator = &mut data.terminator;
        terminator.range = range;
        terminator.kind.operands_mut().for_each(&mut *constant);
        match terminator.kind {
            TerminatorKind::Return => {
                if !direct {
                    data.statements.push(Statement {
                        kind: StatementKind::Assign(
                            dest.clone(),
                            Rvalue::Use(Operand::Move(result.into())),
                        ),
                        range,
                    });
                }
                terminator.kind = target.map_or(TerminatorKind::Unreachable, TerminatorKind::Goto);
            }
            // The exception leaves the inlined code as it left the call.
            TerminatorKind::UnwindResume => match unwind {
                UnwindAction::Cleanup(block) => terminator.kind = TerminatorKind::Goto(block),
                UnwindAction::Continue => {}
                UnwindAction::Terminate | UnwindAction::Unreachable => {
                    terminator.kind = TerminatorKind::UnwindTerminate;
                }
            },
            _ => {}
        }
        terminator.unwind = match (terminator.unwind, unwind) {
            (UnwindAction::Unreachable, _) => UnwindAction::Unreachable,
            // Nothing it does can leave a call that cannot unwind, and a
            // second exception ends the program before any cleanup.
            (_, UnwindAction::Unreachable) => UnwindAction::Unreachable,
            (_, UnwindAction::Terminate) => UnwindAction::Terminate,
            (UnwindAction::Continue, outer) => outer,
            (inner, _) => inner,
        };
        let is_call = matches!(
            terminator.kind,
            TerminatorKind::Call { .. } | TerminatorKind::CallIndirect { .. }
        );
        usage.add(&mut data);
        let added = body.blocks.alloc(data);
        if is_call && let Some(span) = span {
            body.fn_spans.insert(added, span);
        }
    }
    first..body.blocks.len() as u32
}
