//! Closures in a body: their types, calls of values through the
//! `Fn`-family traits, and what each closure captures.
//!
//! A closure's type is unique to its expression ([`TyKind::Closure`]),
//! with its owner's generic parameters, then its kind, signature and the
//! types of what it captures, each inferred like any type. Its
//! signature comes from what it is passed to where that is a call whose
//! bounds name a `Fn`-family trait for the parameter (rustc's
//! `deduce_closure_signature`), which also fixes its kind; else from its
//! annotations and its body.
//!
//! Once the body is inferred, each closure's captures are found as
//! rustc's edition-2021 analysis finds them, innermost first: each use
//! of a place outside the closure (a binding, its fields and what its
//! references point to) is a copy, a move, or a shared or mutable
//! borrow; moved places are captured by value, others (copies too) by
//! reference (all by value with `move`), and a place used whole and in
//! part is captured whole. An element of an array or slice is no such
//! place: indexing borrows the array. Places are cut before a raw
//! pointer's dereference (what it points to is borrowed shared, even to
//! change it), after the last dereference if it is of a shared
//! reference, and when captured by value, before the first dereference
//! and before a field of a type with a `Drop` impl. A closure that moves
//! what it captures is `FnOnce`, one that changes it `FnMut`, any other
//! `Fn`. Its captures are ordered by binding, in the order each is first
//! used, and by field within one.

use rustc_hash::{FxHashMap, FxHashSet};

use flux_hir::{
    BinaryOp, BindingId, Expr, ExprId, FunctionId, Intrinsic, Pat, PatId, Res, Stmt, StructId,
    TypeRefId,
};
use flux_intern::Symbol;
use flux_syntax::TextRange;

use super::{Ctx, Method, OverloadedDeref};
use crate::traits::{Predicate, TraitRef};
use crate::ty::{ClosureArgs, ClosureId, ClosureKind, InferVar, Mutability, Ty, TyKind};

/// How a closure holds a place it captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    ByRef(Mutability),
    /// Exclusive access to an immutable binding holding a mutable reference.
    Unique,
    ByValue,
}

impl CaptureMode {
    /// Shared borrows, then mutable ones, then by value.
    fn rank(self) -> u8 {
        match self {
            CaptureMode::ByRef(Mutability::Not) => 0,
            CaptureMode::Unique => 1,
            CaptureMode::ByRef(Mutability::Mut) => 2,
            CaptureMode::ByValue => 3,
        }
    }
}

/// A step from a binding to a captured place in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureProj {
    Deref,
    Field(u32),
}

/// A place a closure captures: a binding outside it and a path into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub binding: BindingId,
    pub projection: Box<[CaptureProj]>,
    pub mode: CaptureMode,
    /// The place's type.
    pub ty: Ty,
    /// The use that decided how it is captured, where rustc reports
    /// problems with the capture, and whether that use assigns it.
    pub range: TextRange,
    pub assigned: bool,
}

impl Capture {
    /// The type of the closure's field holding it.
    pub fn upvar_ty(&self) -> Ty {
        match self.mode {
            CaptureMode::ByValue => self.ty,
            CaptureMode::ByRef(m) => Ty::new(TyKind::Ref(m, self.ty)),
            CaptureMode::Unique => Ty::new(TyKind::Ref(Mutability::Mut, self.ty)),
        }
    }
}

/// What type checking found about a closure expression.
#[derive(Debug, Clone)]
pub struct ClosureInfo {
    pub ty: Ty,
    pub kind: ClosureKind,
    /// In the order of the closure's fields.
    pub captures: Box<[Capture]>,
    /// The lifetimes explicitly written on the closure's return type.
    pub return_regions: Option<(Box<[crate::regions::Region]>, TextRange)>,
    /// Its signature follows from an expected callable contract (a call's
    /// bounds, function pointer, trait object, or opaque return). References in
    /// its parameter annotations use that contract's binders.
    pub hinted: bool,
}

impl ClosureInfo {
    pub fn id(&self) -> ClosureId {
        match self.ty.kind() {
            TyKind::Closure(id, _) => id,
            _ => unreachable!("closures have closure types"),
        }
    }
}

/// The signature a closure is expected to have: from the bounds of the
/// parameter of the call it is passed to.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hint {
    kind: ClosureKind,
    params: Ty,
    ret: Option<Ty>,
    /// The callee, where rustc reports a closure that does not fit.
    at: TextRange,
}

/// A closure whose captures are not known yet.
#[derive(Debug, Clone)]
pub(super) struct PendingClosure {
    expr: ExprId,
    ty: Ty,
    is_move: bool,
    /// The bindings declared in it, which it does not capture.
    locals: FxHashSet<BindingId>,
}

/// A call of a value of a closure's type, whose method (`call`,
/// `call_mut` or `call_once`) follows from the closure's kind.
#[derive(Debug, Clone, Copy)]
pub(super) struct ClosureCall {
    call: ExprId,
    closure: Ty,
    derefs: u32,
}

/// How a place is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseKind {
    Unique,
    Copy,
    Move,
    Borrow(Mutability),
    /// Assigned, which captures as a mutable borrow does.
    Assign,
}

/// A place outside the closure being analyzed, used in it.
type Place = (BindingId, Vec<CaptureProj>);

/// The uses of places outside one closure, and its own bindings.
struct Uses<'l> {
    locals: &'l FxHashSet<BindingId>,
    found: Vec<(Place, UseKind, TextRange)>,
}

impl Uses<'_> {
    fn add(&mut self, place: Place, kind: UseKind, range: TextRange) {
        if !self.locals.contains(&place.0) {
            self.found.push((place, kind, range));
        }
    }
}

impl Ctx<'_> {
    /// `|params| body`: its type, with the signature `hint` gives, its
    /// annotations, or new variables.
    pub(super) fn infer_closure(
        &mut self,
        id: ExprId,
        params: &[PatId],
        param_types: &[Option<TypeRefId>],
        ret: Option<TypeRefId>,
        body: ExprId,
        is_move: bool,
    ) -> Ty {
        let range = self.range(id);
        let owner = self.closure_owner;
        let mut hint = self.closure_hints.remove(id);
        // Where a function pointer is expected, its signature.
        if hint.is_none()
            && let Some(&expected) = self.expected.get(id)
            && let TyKind::FnPtr(sig) = self.shallow(expected).kind()
        {
            hint = Some(Hint {
                kind: ClosureKind::Fn,
                params: Ty::tuple(sig.params()),
                ret: Some(sig.ret()),
                at: range,
            });
        }
        // Where a `Fn`-family trait object is expected (`&|x| x + 1` for
        // a `&dyn Fn(i32) -> i32`), its trait's, as rustc deduces it.
        if hint.is_none()
            && let Some(&expected) = self.expected.get(id)
            && let TyKind::Dynamic(d) = self.shallow(expected).kind()
            && let Some(kind) = crate::fn_trait_kind(self.items, d.trait_)
            && let [tupled] = d.args
        {
            hint = Some(Hint {
                kind,
                params: *tupled,
                ret: d.assoc(Symbol::intern("Output")),
                at: self.closure_head(id, params, param_types),
            });
        }
        // Where an opaque type's hidden type is expected (a closure
        // returned as `impl Fn(i32) -> i32`), its bounds'.
        if hint.is_none()
            && let Some(&expected) = self.expected.get(id)
        {
            hint = self.opaque_hint(expected, range);
        }
        // Where rustc reports a signature that does not fit: at the
        // callee it is passed to.
        let head = match hint {
            Some(hint) => hint.at,
            None => self.closure_head(id, params, param_types),
        };
        let mut hinted: Option<&'static [Ty]> =
            hint.and_then(|h| match self.normalize(h.params, head).kind() {
                TyKind::Tuple(list) => Some(list),
                _ => None,
            });
        if let Some(expected) = hinted
            && expected.len() != params.len()
        {
            let (want, got) = (expected.len(), params.len());
            self.error(
                head,
                format!(
                    "closure is expected to take {want} argument{}, but it takes {got} argument{}",
                    super::plural(want),
                    super::plural(got)
                ),
            );
            self.mismatched_closures.insert(id);
            hinted = None;
        }
        if hint.is_some() && hinted.is_some() {
            self.hinted_closures.insert(id);
        }
        let mut types = Vec::with_capacity(params.len());
        for (i, &pat) in params.iter().enumerate() {
            let declared = param_types
                .get(i)
                .copied()
                .flatten()
                .map(|t| self.resolve_body_type(t, false, true));
            let expected = hinted.and_then(|h| h.get(i)).copied();
            let ty = match (declared, expected) {
                (Some(declared), Some(expected)) => {
                    let declared = self.normalize(declared, head);
                    let expected = self.normalize(expected, head);
                    if !self.can_unify(declared, expected)
                        || !flux_solve::fn_regions::same_binders(self.items, declared, expected)
                    {
                        if self.mismatched_closures.insert(id) {
                            self.error(head, "type mismatch in closure arguments");
                        }
                    } else {
                        self.unify(declared, expected);
                    }
                    declared
                }
                (Some(ty), None) | (None, Some(ty)) => ty,
                (None, None) => {
                    let at = self.source_map.pats.get(pat).copied().unwrap_or(range);
                    self.new_var(false, at)
                }
            };
            types.push(ty);
            if let Some(written) = param_types.get(i).copied().flatten() {
                self.let_annotations.insert(pat, (written, ty));
            }
        }
        let declared_ret = ret.map(|written| {
            let mut lifetimes = Vec::new();
            crate::regions::lifetimes_in(&self.body.types[written], &mut lifetimes);
            let named = lifetimes.iter().any(|lifetime| !lifetime.is_anonymous());
            self.resolve_body_type(written, named, false)
        });
        // A signature whose parameters did not fit says nothing more.
        let hinted_ret = hint
            .and_then(|h| h.ret)
            .filter(|_| !self.mismatched_closures.contains(&id));
        let ret_ty = match (declared_ret, hinted_ret) {
            (Some(declared), Some(expected)) => {
                let declared = self.normalize(declared, head);
                let expected = self.normalize(expected, head);
                if !flux_solve::fn_regions::same_binders(self.items, declared, expected) {
                    self.error(head, "type mismatch in closure return type");
                } else if self.can_unify(declared, expected) {
                    self.unify(declared, expected);
                }
                declared
            }
            (Some(ty), None) | (None, Some(ty)) => ty,
            (None, None) => self.new_var(false, range),
        };
        let kind = match hint {
            Some(hint) if hinted.is_some() || params.is_empty() => hint.kind.as_ty(),
            _ => self.new_var(false, range),
        };
        let upvars = self.new_var(false, range);
        let sig = Ty::tuple(&[Ty::tuple(&types), ret_ty]);
        let mut args: Vec<Ty> = (self.generics.iter().enumerate())
            .map(|(i, &name)| Ty::param(i as u32, name))
            .collect();
        args.extend([kind, sig, upvars]);
        let index = self.body.closure_index(id);
        let ty = Ty::closure(ClosureId { owner, index }, &args);
        for (&pat, &ty) in params.iter().zip(&types) {
            self.check_pat(pat, ty, false);
        }
        let outer_ret = std::mem::replace(&mut self.ret, ret_ty);
        let mut locals = FxHashSet::default();
        for &pat in params {
            pat_bindings_into(self.body, pat, &mut locals);
        }
        expr_bindings(self.body, body, &mut locals);
        self.closure_locals.push(locals);
        self.expect(body, ret_ty);
        let outer_context = self.const_context.take();
        let body_ty = self.infer_expr(body);
        // Making the closure does not run it.
        self.diverges = false;
        self.coerce(body_ty, ret_ty, body);
        self.const_context = outer_context;
        let locals = self.closure_locals.pop().unwrap_or_default();
        self.ret = outer_ret;
        self.closures.push(PendingClosure {
            expr: id,
            ty,
            is_move,
            locals,
        });
        ty
    }

    /// `|a, b|` of a closure, where rustc reports problems with its
    /// signature: up to the last parameter's end and the `|` after it.
    fn closure_head(
        &self,
        id: ExprId,
        params: &[PatId],
        param_types: &[Option<TypeRefId>],
    ) -> TextRange {
        let range = self.range(id);
        let last = params
            .iter()
            .zip(param_types)
            .next_back()
            .map(|(&pat, ty)| {
                let ty_end = ty.and_then(|t| self.source_map.types.get(t).map(|r| r.end()));
                let pat_end = self.source_map.pats.get(pat).map(|r| r.end());
                ty_end.or(pat_end).unwrap_or(range.start())
            });
        let end = match last {
            Some(end) => end + 1,
            None => range.start() + 2,
        };
        TextRange::new(range.start(), end.min(range.end()))
    }

    /// The signature expected of a closure passed as a parameter of type
    /// `param` to `function` with generic arguments `args`: from its
    /// `Fn`-family bounds on that parameter, the most restrictive one's
    /// kind, and their `Output`.
    pub(super) fn closure_hint(
        &mut self,
        function: FunctionId,
        args: &[Ty],
        param: Ty,
    ) -> Option<Hint> {
        let predicates = flux_solve::traits::predicates_of(self.items, self.sigs, function);
        let projections = flux_solve::traits::declared_projections(self.items, self.sigs, function);
        self.closure_hint_from(&predicates, &projections, args, param)
    }

    pub(super) fn closure_hint_from(
        &mut self,
        predicates: &[crate::Predicate],
        projections: &[crate::Projection],
        args: &[Ty],
        param: Ty,
    ) -> Option<Hint> {
        let param = self.shallow(param);
        if !matches!(param.kind(), TyKind::Infer(_) | TyKind::Param(_)) {
            return None;
        }
        let items = self.items;
        let mut kind: Option<ClosureKind> = None;
        let mut params = None;
        for p in predicates {
            let Some(k) = crate::fn_trait_kind(items, p.trait_ref.trait_)
                .or_else(|| flux_ty_ir::async_fn_trait_kind(items, p.trait_ref.trait_))
            else {
                continue;
            };
            let p = p.subst(args);
            if self.shallow(p.self_ty) != param {
                continue;
            }
            kind = Some(kind.map_or(k, |old| old.min(k)));
            params = p.trait_ref.args.first().copied();
        }
        let (kind, params) = (kind?, params?);
        let range = TextRange::default();
        let params = self.normalize(params, range);
        let ret = projections
            .iter()
            .find_map(|p| {
                let is_output = crate::fn_trait_kind(items, p.alias.trait_)
                    == Some(ClosureKind::FnOnce)
                    && p.alias.name.as_str() == "Output";
                (is_output && self.shallow(p.alias.args[0].subst(args)) == param)
                    .then(|| p.ty.subst(args))
            })
            .map(|ret| self.normalize(ret, range));
        Some(Hint {
            kind,
            params,
            ret,
            at: TextRange::default(),
        })
    }

    /// The signature expected of a closure whose type is `expected`, the
    /// hidden type of one of the body's opaque types, from that type's
    /// `Fn`-family bounds, as rustc deduces it from them.
    fn opaque_hint(&mut self, expected: Ty, at: TextRange) -> Option<Hint> {
        let TyKind::Infer(var) = self.shallow(expected).kind() else {
            return None;
        };
        let owner = self.owner_fn?;
        let vars = self.own_opaques.clone();
        let index = vars
            .iter()
            .position(|&v| matches!(self.shallow(v).kind(), TyKind::Infer(w) if w == var))?;
        let sig = self.sigs.opaques.get(owner)?.get(index)?;
        let mut args = self.own_opaque_args.to_vec();
        args.push(expected);
        let items = self.items;
        let mut kind: Option<ClosureKind> = None;
        let mut params = None;
        for p in sig.predicates.iter() {
            let Some(k) = crate::fn_trait_kind(items, p.trait_ref.trait_)
                .or_else(|| flux_ty_ir::async_fn_trait_kind(items, p.trait_ref.trait_))
            else {
                continue;
            };
            kind = Some(kind.map_or(k, |old| old.min(k)));
            params = p.trait_ref.args.first().map(|&a| a.subst(&args));
        }
        let ret = sig.projections.iter().find_map(|p| {
            let is_output = crate::fn_trait_kind(items, p.alias.trait_)
                == Some(ClosureKind::FnOnce)
                && p.alias.name.as_str() == "Output";
            is_output.then(|| p.ty.subst(&args))
        });
        let ret = ret.map(|r| self.normalize(r, at));
        Some(Hint {
            kind: kind?,
            params: params?,
            ret,
            at,
        })
    }

    /// Notes the signatures expected of the closures among `args`, passed
    /// to `function` with generic arguments `generic_args` as parameters
    /// of types `params`.
    pub(super) fn hint_closure_args(
        &mut self,
        function: FunctionId,
        generic_args: &[Ty],
        params: &[Ty],
        args: &[ExprId],
        at: TextRange,
    ) {
        for (&arg, &param) in args.iter().zip(params) {
            self.hint_closure_arg(param, arg, at, &mut |cx, param| {
                cx.closure_hint(function, generic_args, param)
            });
        }
    }

    pub(super) fn hint_constructor_closure(
        &mut self,
        owner: Ty,
        field: Ty,
        expression: ExprId,
        range: TextRange,
    ) {
        let TyKind::Adt(adt, args) = owner.kind() else {
            return;
        };
        let predicates = self
            .sigs
            .struct_predicates
            .get(adt.strukt)
            .map_or(&[][..], |p| p);
        if predicates.is_empty() {
            return;
        }
        let projections = self
            .sigs
            .struct_projections
            .get(adt.strukt)
            .map_or(&[][..], |p| p);
        self.hint_closure_arg(field, expression, range, &mut |cx, field| {
            cx.closure_hint_from(predicates, projections, args, field)
        });
    }

    fn hint_closure_arg(
        &mut self,
        param: Ty,
        arg: ExprId,
        at: TextRange,
        hint: &mut impl FnMut(&mut Self, Ty) -> Option<Hint>,
    ) {
        let mut closure = self.blame(arg);
        if let Expr::Tuple(fields) = self.body.exprs[closure] {
            if let TyKind::Tuple(elements) = self.shallow(param).kind()
                && self.body.lists[fields].len() == elements.len()
            {
                for (&field, &ty) in self.body.lists[fields].iter().zip(elements) {
                    self.hint_closure_arg(ty, field, at, hint);
                }
            }
            return;
        }
        // A borrowed closure is expected to be what a reference refers to.
        let mut param = param;
        while let Expr::Ref { expr, .. } = self.body.exprs[closure] {
            let TyKind::Ref(_, inner) = self.shallow(param).kind() else {
                return;
            };
            param = inner;
            closure = expr;
        }
        if matches!(self.body.exprs[closure], Expr::Closure { .. })
            && let Some(hint) = hint(self, param)
        {
            self.closure_hints.insert(closure, Hint { at, ..hint });
        }
    }

    /// An owning constructor still infers a sized payload, but a surrounding
    /// unsizing coercion can supply the signature of a closure or async block.
    pub(super) fn hint_unsizing_constructor(
        &mut self,
        expr: ExprId,
        ret: Ty,
        params: &[Ty],
        args: &[ExprId],
    ) {
        let Some(&expected) = self.expected.get(expr) else {
            return;
        };
        let expected = self.shallow(expected);
        let ret = self.shallow(ret);
        let Some((wanted, actual)) = flux_solve::box_pointee(expected)
            .zip(flux_solve::box_pointee(ret))
            .or_else(|| crate::shared_pointees(self.items, expected, ret))
            .or_else(|| self.pinned_pointees(expected, ret))
        else {
            return;
        };
        let wanted = self.shallow(wanted);
        let TyKind::Dynamic(object) = wanted.kind() else {
            return;
        };
        let output = Symbol::intern("Output");
        if self.items.traits[object.trait_]
            .lang
            .is_some_and(|lang| lang.as_str() == "future_trait")
        {
            let Some(ret) = object.assoc(output) else {
                return;
            };
            for (&argument, &param) in args.iter().zip(params) {
                if self.shallow(param) != self.shallow(actual) {
                    continue;
                }
                let Expr::Call { callee, args } = self.body.exprs[self.blame(argument)] else {
                    continue;
                };
                if let Expr::Path(Res::Function(function)) = self.body.exprs[callee]
                    && self.items.functions[function].intrinsic == Some(Intrinsic::CoroutineNew)
                    && let &[closure] = &self.body.lists[args]
                {
                    self.closure_hints.insert(
                        closure,
                        Hint {
                            kind: ClosureKind::FnOnce,
                            params: Ty::UNIT,
                            ret: Some(ret),
                            at: self.range(argument),
                        },
                    );
                }
            }
            return;
        }
        let direct = crate::fn_trait_kind(self.items, object.trait_);
        let Some((kind, inputs)) = direct.map(|kind| (kind, object.args)).or_else(|| {
            self.fn_bound(wanted)
                .map(|(kind, bound)| (kind, bound.args))
        }) else {
            return;
        };
        let [tupled] = inputs else {
            return;
        };
        let ret = if direct.is_some() {
            object.assoc(output)
        } else {
            flux_solve::traits::dyn_projections(self.items, self.sigs, wanted, object)
                .into_iter()
                .find(|projection| {
                    projection.alias.name == output
                        && crate::fn_trait_kind(self.items, projection.alias.trait_)
                            == Some(ClosureKind::FnOnce)
                        && projection.alias.args == [wanted, *tupled]
                })
                .map(|projection| projection.ty)
        };
        for (&argument, &param) in args.iter().zip(params) {
            if self.shallow(param) != self.shallow(actual) {
                continue;
            }
            let mut closure = self.blame(argument);
            while let Expr::Ref { expr, .. } = self.body.exprs[closure] {
                closure = expr;
            }
            if matches!(self.body.exprs[closure], Expr::Closure { .. }) {
                self.closure_hints.insert(
                    closure,
                    Hint {
                        kind,
                        params: *tupled,
                        ret,
                        at: self.range(argument),
                    },
                );
            }
        }
    }

    /// `Fn::call` and the other methods may be called by name only
    /// with the unstable `fn_traits` feature.
    pub(super) fn check_fn_trait_method(&mut self, function: FunctionId, at: TextRange) {
        let items = self.items;
        let Some(flux_hir::Owner::Trait(t)) = items.functions[function].owner else {
            return;
        };
        if !items.is_core(self.module) {
            if crate::fn_trait_kind(items, t).is_some() {
                self.error(at, "use of unstable library feature `fn_traits`");
            } else if flux_ty_ir::async_fn_trait_kind(items, t).is_some() {
                self.error(at, "use of unstable library feature `async_fn_traits`");
            }
        }
    }

    /// Whether `expr` is a closure, which arguments infer after the
    /// others, as rustc does, so that it may know their types.
    pub(super) fn is_closure(&self, expr: ExprId) -> bool {
        match self.body.exprs[self.blame(expr)] {
            Expr::Closure { .. } => true,
            Expr::Ref { expr, .. } => self.is_closure(expr),
            _ => false,
        }
    }

    /// The `Fn`-family trait (the first of `Fn`, `FnMut` and `FnOnce`)
    /// that `base`, a type parameter, alias, opaque type or trait object,
    /// is bound by, and the bound.
    fn fn_bound(&mut self, base: Ty) -> Option<(ClosureKind, TraitRef)> {
        let items = self.items;
        // An opaque type's bounds are its own, and a trait object's its
        // trait.
        let own = match base.kind() {
            TyKind::Opaque(opaque) => flux_solve::traits::opaque_bounds(self.sigs, opaque),
            TyKind::Dynamic(d) => flux_solve::traits::dyn_bounds(self.sigs, base, d),
            _ => Vec::new(),
        };
        let kinds = [ClosureKind::Fn, ClosureKind::FnMut, ClosureKind::FnOnce];
        let find = |kind, t| {
            let bound = self
                .param_env
                .iter()
                .chain(&own)
                .find(|p| p.trait_ref.trait_ == t && p.self_ty == base)?;
            Some((kind, bound.trait_ref))
        };
        kinds
            .into_iter()
            .find_map(|kind| find(kind, crate::fn_trait(items, kind)?))
            .or_else(|| {
                kinds
                    .into_iter()
                    .find_map(|kind| find(kind, flux_ty_ir::async_fn_trait(items, kind)?))
            })
    }

    /// A call of a value, `f(x)`: of a closure, or of a type parameter
    /// or trait object with a `Fn`-family bound, through references and
    /// other dereferences (`Box<dyn Fn()>`, `&Arc<dyn Fn()>`), as rustc
    /// autoderefs the callee.
    pub(super) fn infer_value_call(
        &mut self,
        id: ExprId,
        callee: ExprId,
        callee_ty: Ty,
        args: &[ExprId],
    ) -> Ty {
        if let Some(context) = self.const_context {
            self.error(
                self.range(id),
                format!("cannot call non-const closure in {context}"),
            );
        }
        let range = self.range(callee);
        let mut base = self.shallow(callee_ty);
        let mut derefs = 0;
        let mut steps: Vec<OverloadedDeref> = Vec::new();
        // Whether a step past references reached `base`.
        let mut through_pointer = false;
        let found = loop {
            if let Some(inner) = flux_solve::box_pointee(base)
                && let Some(found) = self.fn_bound(inner)
            {
                break Some(found);
            }
            match base.kind() {
                TyKind::Closure(..) | TyKind::FnPtr(_) => break None,
                TyKind::Param(_) | TyKind::Alias(_) | TyKind::Opaque(_) | TyKind::Dynamic(_) => {
                    base = self.known(base);
                    if let Some(found) = self.fn_bound(base) {
                        break Some(found);
                    }
                }
                TyKind::Adt(..) if args.is_empty() => {
                    // A concrete wrapper may implement the call directly.
                    // Check its unit argument contract before dereferencing
                    // to a closure that might only support a borrowed call.
                    let args = Ty::list(&[Ty::UNIT]);
                    let direct = [ClosureKind::Fn, ClosureKind::FnMut, ClosureKind::FnOnce]
                        .into_iter()
                        .find_map(|kind| {
                            let trait_ = crate::fn_trait(self.items, kind)?;
                            self.probe(|cx| cx.may_hold(base, trait_, Some(args), 0))
                                .then(|| {
                                    (
                                        kind,
                                        TraitRef {
                                            trait_,
                                            name: self.items.traits[trait_].name,
                                            args,
                                        },
                                    )
                                })
                        });
                    if let Some((kind, trait_ref)) = direct {
                        self.register(
                            trait_ref.with_self(base),
                            range,
                            super::solve::ObligationKind::Bound,
                        );
                        break Some((kind, trait_ref));
                    }
                }
                _ => {}
            }
            let is_ref = matches!(base.kind(), TyKind::Ref(..));
            match self.deref_step(base, range).filter(|_| derefs < 128) {
                Some((next, overloaded)) => {
                    if overloaded {
                        steps.push(OverloadedDeref {
                            step: derefs,
                            mutability: Mutability::Not,
                            ty: base,
                            target: next,
                        });
                    }
                    through_pointer |= !is_ref;
                    base = next;
                    derefs += 1;
                }
                None => break None,
            }
        };
        match base.kind() {
            TyKind::FnPtr(sig) => {
                self.field_derefs.insert(id, derefs);
                self.record_overloaded_derefs(id, &steps);
                self.call_value(id, callee, sig, None, args)
            }
            TyKind::Closure(_, closure_args) if !through_pointer => {
                let parts = ClosureArgs::split(closure_args);
                let params = match self.shallow(parts.params()).kind() {
                    TyKind::Tuple(list) => list,
                    _ => &[],
                };
                self.check_value_call_args(callee, params, args);
                self.closure_calls.push(ClosureCall {
                    call: id,
                    closure: base,
                    derefs,
                });
                parts.ret()
            }
            _ if let Some((kind, trait_ref)) = found => {
                let items = self.items;
                if kind == ClosureKind::FnOnce && base.is_dyn() {
                    self.error(range, "calling a `dyn FnOnce` value is not supported yet");
                    self.infer_args(args);
                    return Ty::ERROR;
                }
                // A bound's arguments may name projections that an
                // `impl` decides (`F: FnOnce(&Self::Item)`).
                let tupled = trait_ref.args.first().copied().unwrap_or(Ty::ERROR);
                let tupled = self.normalize(tupled, range);
                let params = match tupled.kind() {
                    TyKind::Tuple(list) => list,
                    _ => &[],
                };
                self.check_value_call_args(callee, params, args);
                self.record_overloaded_derefs(id, &steps);
                self.record_fn_call(id, trait_ref.trait_, base, tupled, derefs);
                let (output_trait, output_name) =
                    if flux_ty_ir::async_fn_trait_kind(items, trait_ref.trait_).is_some() {
                        if kind == ClosureKind::FnOnce {
                            (flux_ty_ir::async_fn_trait(items, kind), "CallOnceFuture")
                        } else {
                            (
                                flux_ty_ir::async_fn_trait(items, ClosureKind::FnMut),
                                "CallRefFuture",
                            )
                        }
                    } else {
                        (crate::fn_trait(items, ClosureKind::FnOnce), "Output")
                    };
                let Some(output_trait) = output_trait else {
                    return Ty::ERROR;
                };
                let output_trait = TraitRef {
                    trait_: output_trait,
                    name: items.traits[output_trait].name,
                    args: Ty::list(&[tupled]),
                };
                let output = flux_solve::traits::alias_of(
                    items,
                    output_trait,
                    base,
                    Symbol::intern(output_name),
                );
                self.normalize(Ty::alias(output), self.range(id))
            }
            TyKind::Closure(..) => {
                self.error(
                    range,
                    "calling a closure behind a smart pointer is not supported yet",
                );
                self.infer_args(args);
                Ty::ERROR
            }
            TyKind::Infer(var) if self.general_var(var) => {
                self.annotations_needed(callee, var, range);
                self.infer_args(args);
                Ty::ERROR
            }
            _ => {
                self.not_callable(callee, callee_ty);
                self.infer_args(args);
                Ty::ERROR
            }
        }
    }

    /// The arguments of a call of a value whose parameters are `params`.
    fn check_value_call_args(&mut self, callee: ExprId, params: &[Ty], args: &[ExprId]) {
        self.check_arity(
            self.range(callee),
            "function",
            (params.len(), args.len()),
            false,
        );
        for (i, &arg) in args.iter().enumerate() {
            if let Some(&param) = params.get(i) {
                self.expect(arg, param);
            }
            let ty = self.infer_expr(arg);
            if let Some(&param) = params.get(i) {
                self.coerce(ty, param, arg);
            }
        }
    }

    /// Records call `id` as a call of the `kind` trait's method on a
    /// `self_ty`, with the arguments as the tuple `tupled`.
    fn record_fn_call(
        &mut self,
        id: ExprId,
        trait_: flux_hir::TraitId,
        self_ty: Ty,
        tupled: Ty,
        derefs: u32,
    ) {
        let items = self.items;
        let async_kind = flux_ty_ir::async_fn_trait_kind(items, trait_);
        let kind = async_kind
            .or_else(|| crate::fn_trait_kind(items, trait_))
            .expect("a callable has a call trait");
        let (name, autoref) = match kind {
            ClosureKind::Fn => ("call", Some(Mutability::Not)),
            ClosureKind::FnMut => ("call_mut", Some(Mutability::Mut)),
            ClosureKind::FnOnce => ("call_once", None),
        };
        let name = if async_kind.is_some() {
            Symbol::intern(&format!("async_{name}"))
        } else {
            Symbol::intern(name)
        };
        let Some(function) = items.traits[trait_].function(items, name) else {
            return;
        };
        self.methods.insert(
            id,
            Method {
                function,
                derefs,
                autoref,
                unsize: false,
            },
        );
        self.calls.insert(id, (function, vec![self_ty, tupled]));
        if kind == ClosureKind::FnMut
            && let Expr::Call { callee, .. } = self.body.exprs[id]
        {
            let range = self.range(callee);
            self.make_derefs_mutable(id, range);
            self.mutable_place(callee, false, range);
        }
    }

    /// Callable trait arguments are type equalities. Expression coercions may
    /// specialize a pointer, but selecting Fn must retain nested binders.
    pub(super) fn unify_callable_types(&mut self, a: Ty, b: Ty) -> bool {
        // Late parser inputs can determine projections in a callback tuple.
        // Keep unknown projections pending under the ordinary caller guards.
        let a = self.known(a);
        let a = self.normalize(a, TextRange::default());
        let b = self.known(b);
        let b = self.normalize(b, TextRange::default());
        if !self.unify(a, b) {
            return false;
        }
        let a = self.known(a);
        let b = self.known(b);
        flux_solve::fn_regions::same_binders(self.items, a, b)
    }

    /// For the solver: whether a `Fn`-family bound of kind `kind` with
    /// parameters `params` on closure type `closure` holds, recording the
    /// kind to check if the closure's is not known yet.
    pub(super) fn select_closure_fn(&mut self, closure: Ty, kind: ClosureKind, params: Ty) -> bool {
        let TyKind::Closure(id, args) = closure.kind() else {
            return false;
        };
        let parts = ClosureArgs::split(args);
        if !self.unify_callable_types(params, parts.params()) {
            // Reported at the closure already.
            return (self.closure_expr(id))
                .is_some_and(|expr| self.mismatched_closures.contains(&expr));
        }
        match ClosureKind::from_ty(self.shallow(parts.kind)) {
            Some(actual) if actual > kind => {
                if let Some(expr) = self.closure_expr(id) {
                    self.report_closure_kind(expr, kind, actual);
                }
                true
            }
            Some(_) => true,
            None => {
                if let Some(expr) = self.closure_expr(id) {
                    self.kind_requirements.push((expr, kind));
                }
                true
            }
        }
    }

    fn report_closure_kind(&mut self, expr: ExprId, expected: ClosureKind, actual: ClosureKind) {
        if self.mismatched_closures.insert(expr) {
            self.error(
                self.range(expr),
                format!(
                    "expected a closure that implements the `{}` trait, but this closure only implements `{}`",
                    expected.name(),
                    actual.name()
                ),
            );
        }
    }

    /// Finds what each closure captures and its kind, innermost first,
    /// then the methods its calls call and whether the bounds it was
    /// expected to meet hold.
    pub(super) fn analyze_closures(&mut self) {
        let mut pending = std::mem::take(&mut self.closures);
        pending.sort_by_key(|c| c.expr.into_raw());
        let mut calls: rustc_hash::FxHashMap<ExprId, Vec<ClosureCall>> = Default::default();
        for call in std::mem::take(&mut self.closure_calls) {
            if let TyKind::Closure(id, _) = call.closure.kind()
                && let Some(expr) = self.closure_expr(id)
            {
                calls.entry(expr).or_default().push(call);
            }
        }
        let mut required: rustc_hash::FxHashMap<ExprId, Vec<ClosureKind>> = Default::default();
        for (expr, kind) in std::mem::take(&mut self.kind_requirements) {
            required.entry(expr).or_default().push(kind);
        }
        let reified = std::mem::take(&mut self.reified_closures);
        for closure in pending {
            let info = self.analyze_closure(&closure);
            for &(expr, closure_ty, pointer) in &reified {
                if self.shallow_closure_expr(closure_ty) == Some(closure.expr)
                    && !info.captures.is_empty()
                {
                    let range = self.range(self.blame(expr));
                    self.mismatch(pointer, closure_ty, range);
                }
            }
            let TyKind::Closure(_, args) = closure.ty.kind() else {
                continue;
            };
            let parts = ClosureArgs::split(args);
            let upvars: Vec<Ty> = info.captures.iter().map(Capture::upvar_ty).collect();
            self.unify(parts.upvars, Ty::tuple(&upvars));
            let kind = match ClosureKind::from_ty(self.shallow(parts.kind)) {
                Some(kind) => kind,
                None => {
                    self.unify(parts.kind, info.kind.as_ty());
                    info.kind
                }
            };
            self.closure_infos
                .insert(closure.expr, ClosureInfo { kind, ..info });
            // Calls of it, now that its kind is known.
            for call in calls.remove(&closure.expr).unwrap_or_default() {
                let params = parts.params();
                if let Some(trait_) = crate::fn_trait(self.items, kind) {
                    self.record_fn_call(call.call, trait_, call.closure, params, call.derefs);
                }
            }
            for expected in required.remove(&closure.expr).unwrap_or_default() {
                if kind > expected {
                    self.report_closure_kind(closure.expr, expected, kind);
                }
            }
        }
    }

    fn shallow_closure_expr(&mut self, ty: Ty) -> Option<ExprId> {
        match self.shallow(ty).kind() {
            TyKind::Closure(id, _) => self.closure_expr(id),
            _ => None,
        }
    }

    /// The expression of a closure of this body.
    pub(super) fn closure_expr(&self, id: ClosureId) -> Option<ExprId> {
        (id.owner == self.closure_owner).then(|| self.body.closures[id.index as usize])
    }

    /// Integer and float variables take their defaults, `i32` and
    /// `f64`, as rustc's fallback does before it analyzes closures.
    pub(super) fn default_numeric_vars(&mut self) {
        for var in 0..self.vars.len() as u32 {
            let default = match self.vars[var as usize].0 {
                super::VarValue::Unknown { float: true, .. } => Ty::float(crate::FloatTy::F64),
                super::VarValue::Unknown { int: true, .. } => Ty::int(crate::IntTy::I32),
                _ => continue,
            };
            self.set_var(InferVar(var), super::VarValue::Known(default));
        }
        self.select_obligations();
    }

    /// The captures and kind of one closure, whose nested closures are
    /// analyzed already.
    fn analyze_closure(&mut self, closure: &PendingClosure) -> ClosureInfo {
        let body = self.body;
        let Expr::Closure {
            body: closure_body, ..
        } = &body.exprs[closure.expr]
        else {
            unreachable!("pending closures are closures")
        };
        let mut uses = Uses {
            locals: &closure.locals,
            found: Vec::new(),
        };
        self.walk(*closure_body, &mut uses);
        let mut found = uses.found;
        // What is reached through a raw pointer is borrowed shared, even
        // to change it: the pointer is what is captured.
        for (place, use_kind, _) in &mut found {
            if matches!(use_kind, UseKind::Borrow(Mutability::Mut) | UseKind::Assign)
                && self.through_raw_ptr(place)
            {
                *use_kind = UseKind::Borrow(Mutability::Not);
            }
        }
        if let Some(&is_move) = body.async_closure_bodies.get(closure.expr) {
            let mut captures = found
                .iter()
                .filter(|(place, _, _)| body.move_captures.get(place.0).is_none());
            let lends = if is_move {
                !captures
                    .clone()
                    .any(|(_, use_kind, _)| *use_kind == UseKind::Move)
                    && captures.any(|(place, _, _)| {
                        // A dereference can use a copy of the shared reference
                        // in the future without borrowing the closure's storage.
                        place.1.first() != Some(&CaptureProj::Deref)
                            || !matches!(
                                self.known_binding_ty(place.0).kind(),
                                TyKind::Ref(Mutability::Not, _)
                            )
                    })
            } else {
                captures.any(|(_, use_kind, _)| {
                    matches!(
                        use_kind,
                        UseKind::Borrow(Mutability::Mut) | UseKind::Unique | UseKind::Assign
                    )
                })
            };
            if lends {
                self.async_once_only.insert(closure.expr);
            }
        }
        // The kind, from how the places are used.
        // The outer async closure constructs its coroutine with captured
        // values. Consuming that closure lets the future take those values.
        let once_only = matches!(body.exprs[*closure_body], Expr::Call { args, .. }
            if matches!(&body.lists[args], [future] if self.async_once_only.contains(future)));
        let mut kind = if once_only
            || matches!(
                body.exprs[closure.expr],
                Expr::Closure { is_async: true, .. }
            ) {
            ClosureKind::FnOnce
        } else {
            ClosureKind::Fn
        };
        for (_, use_kind, _) in &found {
            let k = match use_kind {
                UseKind::Move => ClosureKind::FnOnce,
                UseKind::Borrow(Mutability::Mut) | UseKind::Unique | UseKind::Assign => {
                    ClosureKind::FnMut
                }
                _ => ClosureKind::Fn,
            };
            kind = kind.max(k);
        }
        // The places, as few and as short as rustc's.
        let mut captures = PendingCaptures::default();
        for (mut place, use_kind, range) in found {
            let mut mode = match use_kind {
                UseKind::Unique => CaptureMode::Unique,
                UseKind::Move => CaptureMode::ByValue,
                UseKind::Copy => CaptureMode::ByRef(Mutability::Not),
                UseKind::Borrow(m) => CaptureMode::ByRef(m),
                UseKind::Assign => CaptureMode::ByRef(Mutability::Mut),
            };
            if matches!(
                self.expression_edition(closure.expr),
                flux_syntax::Edition::E2015 | flux_syntax::Edition::E2018
            ) {
                self.shorten_capture(&mut place, &mut mode, 0);
            }
            let move_capture = closure.is_move || body.move_captures.get(place.0).is_some();
            let (place, mode) = self.truncate_capture(place, mode, move_capture);
            let assigned = use_kind == UseKind::Assign;
            captures.insert((place, mode, range, assigned), |place, len| {
                self.reborrows_mut(place, len)
            });
        }
        let captures = captures.ordered();
        let captures = captures
            .into_iter()
            .map(|((binding, projection), mode, range, assigned)| {
                let ty = self.capture_place_ty(binding, &projection);
                Capture {
                    binding,
                    projection: projection.into(),
                    mode,
                    ty,
                    range,
                    assigned,
                }
            })
            .collect();
        ClosureInfo {
            return_regions: None,
            ty: closure.ty,
            kind,
            captures,
            hinted: self.hinted_closures.contains(&closure.expr),
        }
    }

    /// Whether `place` is reached through a raw pointer.
    fn through_raw_ptr(&mut self, (binding, proj): &Place) -> bool {
        let mut ty = self.known_binding_ty(*binding);
        for &p in proj {
            if p == CaptureProj::Deref && matches!(ty.kind(), TyKind::RawPtr(..)) {
                return true;
            }
            ty = self.project_ty(ty, p);
        }
        false
    }

    /// Whether the part of `place` after its first `len` projections
    /// dereferences a `&mut`. To change what that refers to from a shorter
    /// place needs a unique borrow of that place, not a mutable one.
    fn reborrows_mut(&mut self, (binding, proj): &Place, len: usize) -> bool {
        let mut ty = self.capture_place_ty(*binding, &proj[..len]);
        for &p in &proj[len..] {
            if p == CaptureProj::Deref && matches!(ty.kind(), TyKind::Ref(Mutability::Mut, _)) {
                return true;
            }
            ty = self.project_ty(ty, p);
        }
        false
    }

    /// Cuts `place`, captured in `mode`, to its first `len` projections
    /// (rustc's `truncate_place_to_len_and_update_capture_kind`).
    fn shorten_capture(&mut self, place: &mut Place, mode: &mut CaptureMode, len: usize) {
        if len < place.1.len() {
            if *mode == CaptureMode::ByRef(Mutability::Mut) && self.reborrows_mut(place, len) {
                *mode = CaptureMode::Unique;
            }
            place.1.truncate(len);
        }
    }

    /// `place`, used in `mode`, as rustc captures it (its
    /// `process_collected_capture_information`): unless moved, cut before a
    /// field of a packed struct, which cannot be borrowed; cut before a
    /// dereference of a raw pointer; after the last dereference if that is of a shared
    /// reference, as what is behind it can only be read; by value (all
    /// places with `move`), before the first dereference and before a
    /// field of a type with a `Drop` impl, which cannot be moved out of
    /// unless it is `Copy`.
    fn truncate_capture(
        &mut self,
        mut place: Place,
        mut mode: CaptureMode,
        is_move: bool,
    ) -> (Place, CaptureMode) {
        // The type before each projection.
        let mut tys = Vec::with_capacity(place.1.len());
        let mut ty = self.known_binding_ty(place.0);
        for &p in &place.1 {
            tys.push(ty);
            ty = self.project_ty(ty, p);
        }
        // The first field of a struct that is so.
        let field_of = |tys: &[Ty], proj: &[CaptureProj], test: &dyn Fn(StructId) -> bool| {
            proj.iter().zip(tys).position(|(p, ty)| {
                matches!(p, CaptureProj::Field(_))
                    && matches!(ty.kind(), TyKind::Adt(adt, _) if test(adt.strukt))
            })
        };
        if mode != CaptureMode::ByValue
            && let Some(i) = field_of(&tys, &place.1, &|s| {
                self.items.structs[s].repr_pack.is_some()
            })
        {
            self.shorten_capture(&mut place, &mut mode, i);
        }
        // Capturing an integer field separately would eagerly read bytes
        // that a union has not necessarily initialized. Capture its storage.
        if let Some(i) = field_of(&tys, &place.1, &|s| self.items.structs[s].is_union) {
            self.shorten_capture(&mut place, &mut mode, i);
        }
        let (binding, mut proj) = place;
        let raw = (0..proj.len()).find(|&i| {
            proj[i] == CaptureProj::Deref && matches!(tys[i].kind(), TyKind::RawPtr(..))
        });
        if let Some(i) = raw {
            proj.truncate(i);
        }
        if let Some(i) = proj.iter().rposition(|&p| p == CaptureProj::Deref)
            && let TyKind::Ref(Mutability::Not, _) = tys[i].kind()
        {
            proj.truncate(i + 1);
        }
        if is_move {
            mode = CaptureMode::ByValue;
        }
        if mode == CaptureMode::ByValue {
            if let Some(i) = proj.iter().position(|&p| p == CaptureProj::Deref) {
                proj.truncate(i);
            }
            let ty = if proj.len() < tys.len() {
                tys[proj.len()]
            } else {
                ty
            };
            if !self.is_copy_ty(ty) {
                let dropped = (0..proj.len()).find(|&i| match tys[i].kind() {
                    TyKind::Adt(adt, _) => {
                        flux_solve::traits::drop_impl(self.items, self.sigs, adt.strukt).is_some()
                    }
                    _ => false,
                });
                if let Some(i) = dropped {
                    proj.truncate(i);
                }
            }
        }
        ((binding, proj), mode)
    }

    fn known_binding_ty(&mut self, binding: BindingId) -> Ty {
        let ty = self
            .binding_types
            .get(binding)
            .copied()
            .unwrap_or(Ty::ERROR);
        self.known(ty)
    }

    /// The type of a part of a value of type `ty`.
    fn project_ty(&mut self, ty: Ty, proj: CaptureProj) -> Ty {
        let ty = self.known(ty);
        match (proj, ty.kind()) {
            (CaptureProj::Deref, TyKind::Ref(_, t) | TyKind::RawPtr(_, t)) => self.known(t),
            (CaptureProj::Deref, TyKind::Adt(..)) if let Some(t) = flux_solve::box_pointee(ty) => {
                self.known(t)
            }
            (CaptureProj::Field(i), _) => {
                let field = flux_solve::variant_fields(self.sigs, ty, 0)
                    .and_then(|f| f.get(i as usize).copied())
                    .unwrap_or(Ty::ERROR);
                let field = self.normalize(field, TextRange::default());
                self.known(field)
            }
            _ => Ty::ERROR,
        }
    }

    fn capture_place_ty(&mut self, binding: BindingId, proj: &[CaptureProj]) -> Ty {
        let mut ty = self.known_binding_ty(binding);
        for &p in proj {
            ty = self.project_ty(ty, p);
        }
        ty
    }

    /// The place `expr` denotes, if it is a place: a binding, or a field
    /// or dereference of a place.
    /// An element of an array or slice is captured as the whole array
    /// or slice, as in rustc.
    fn capture_place(&self, expr: ExprId) -> Option<Place> {
        self.capture_place_in(expr).map(|(place, _)| place)
    }

    pub(super) fn captures_place(&self, expr: ExprId) -> bool {
        self.closure_locals.last().is_some_and(|locals| {
            matches!(self.capture_place_in(expr), Some(((binding, _), None)) if !locals.contains(&binding))
        })
    }

    /// [`Self::capture_place`], and whether it stops before `expr`: at an
    /// index, whose array or slice it is, or at an overloaded
    /// dereference, whose base it is.
    fn capture_place_in(&self, expr: ExprId) -> Option<(Place, Option<Stop>)> {
        // The base's dereferences, up to the first overloaded one.
        let derefs = |proj: &mut Vec<CaptureProj>| -> Option<Stop> {
            let n = self.field_derefs.get(expr).copied().unwrap_or(0);
            let overloaded = self.overloaded_derefs.get(expr).and_then(|s| s.first());
            let builtin = overloaded.map_or(n, |o| o.step);
            proj.extend((0..builtin).map(|_| CaptureProj::Deref));
            overloaded.map(|o| Stop::Overloaded(o.mutability))
        };
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(binding)) => Some(((binding, Vec::new()), None)),
            Expr::Field { expr: base, .. } => {
                let ((binding, mut proj), stop) = self.capture_place_in(base)?;
                if stop.is_some() {
                    return Some(((binding, proj), stop));
                }
                let stop = derefs(&mut proj);
                if stop.is_none() {
                    proj.push(CaptureProj::Field(self.field_indices.get(expr).copied()?));
                }
                Some(((binding, proj), stop))
            }
            Expr::Index { base, .. } => {
                let ((binding, mut proj), stop) = self.capture_place_in(base)?;
                if stop.is_some() {
                    return Some(((binding, proj), stop));
                }
                let stop = derefs(&mut proj);
                Some(((binding, proj), stop.or(Some(Stop::Indexed))))
            }
            Expr::Unary {
                op: flux_hir::UnaryOp::Deref,
                operand,
            } => {
                let ((binding, mut proj), stop) = self.capture_place_in(operand)?;
                if stop.is_some() {
                    return Some(((binding, proj), stop));
                }
                if let Some(o) = self.overloaded_derefs.get(expr).and_then(|s| s.first()) {
                    return Some(((binding, proj), Some(Stop::Overloaded(o.mutability))));
                }
                proj.push(CaptureProj::Deref);
                Some(((binding, proj), None))
            }
            _ => None,
        }
    }

    /// The indices in the place expression `expr`, which are evaluated
    /// for their values after the place they index is used, innermost
    /// first, as rustc walks them.
    fn walk_indices(&mut self, expr: ExprId, uses: &mut Uses<'_>) {
        let mut indices = Vec::new();
        let mut e = expr;
        loop {
            match self.body.exprs[e] {
                Expr::Field { expr: base, .. }
                | Expr::Unary {
                    op: flux_hir::UnaryOp::Deref,
                    operand: base,
                } => e = base,
                Expr::Index { base, index } => {
                    indices.push(index);
                    e = base;
                }
                _ => break,
            }
        }
        for &index in indices.iter().rev() {
            self.consume(index, uses);
        }
    }

    pub(super) fn is_copy_ty(&mut self, ty: Ty) -> bool {
        let ty = self.known(ty);
        let ty = if ty.has_aliases() {
            flux_solve::traits::normalize(self.items, self.sigs, &self.env_projections, ty)
        } else {
            ty
        };
        if flux_solve::traits::is_copy_in(
            self.items,
            self.sigs,
            &self.param_env,
            &self.unsized_params,
            ty,
        ) {
            return true;
        }
        if ty.has_aliases()
            && let Some(&copy) = self.items.lang_traits.get(&flux_intern::sym::copy)
        {
            return flux_solve::traits::RigidSolver::new(
                self.items,
                self.sigs,
                &self.param_env,
                &self.env_projections,
                &self.unsized_params,
            )
            .holds(
                Predicate {
                    self_ty: ty,
                    trait_ref: crate::TraitRef {
                        trait_: copy,
                        name: self.items.traits[copy].name,
                        args: Ty::list(&[]),
                    },
                },
                &mut Vec::new(),
            );
        }
        false
    }

    /// A use of the place `expr` denotes, as `kind` finds it from the
    /// place, then its indices; false if `expr` is not a place.
    ///
    /// An element of an array or slice is not a place a closure captures:
    /// rustc's capture analysis runs before builtin indexing is told from
    /// `Index::index`, so indexing borrows the place indexed (mutably if
    /// the element is used mutably), whatever is done with the element.
    fn use_place(
        &mut self,
        expr: ExprId,
        kind: impl FnOnce(&mut Self, &Place) -> UseKind,
        uses: &mut Uses<'_>,
    ) -> bool {
        self.use_place_deref(expr, 0, kind, uses)
    }

    /// Copied if `ty` is `Copy`, else moved.
    fn by_value(&mut self, ty: Ty) -> UseKind {
        if self.is_copy_ty(ty) {
            UseKind::Copy
        } else {
            UseKind::Move
        }
    }

    /// `expr` used by value: a place is copied or moved.
    fn consume(&mut self, expr: ExprId, uses: &mut Uses<'_>) {
        if let Some(&m) = self.reborrows.get(expr) {
            let derefs = self.deref_coercions.get(expr).copied().unwrap_or(1);
            // A coercion borrows the base of its first overloaded deref.
            let (derefs, m) = match self.coercion_derefs.get(expr).and_then(|s| s.first()) {
                Some(o) => (o.step, o.mutability),
                None => (derefs, m),
            };
            let reborrow = |_: &mut Self, _: &Place| UseKind::Borrow(m);
            if self.use_place_deref(expr, derefs, reborrow, uses) {
                return;
            }
        }
        let ty = self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        if !self.use_place(expr, |this, _| this.by_value(ty), uses) {
            self.walk(expr, uses);
        }
    }

    /// [`Self::use_place`] of the place `expr` denotes dereferenced
    /// `derefs` times.
    fn use_place_deref(
        &mut self,
        expr: ExprId,
        derefs: u32,
        kind: impl FnOnce(&mut Self, &Place) -> UseKind,
        uses: &mut Uses<'_>,
    ) -> bool {
        let Some((place, stop)) = self.capture_place_in(expr) else {
            return false;
        };
        let (binding, mut proj) = place;
        if stop.is_none() {
            proj.extend((0..derefs).map(|_| CaptureProj::Deref));
        }
        let place = (binding, proj);
        let kind = match stop {
            // An overloaded deref always borrows its base, even when the
            // resulting place is copied or matched only by wildcards.
            Some(Stop::Overloaded(m)) => UseKind::Borrow(m),
            Some(Stop::Indexed) => match kind(self, &place) {
                UseKind::Borrow(Mutability::Mut) | UseKind::Assign => {
                    UseKind::Borrow(Mutability::Mut)
                }
                _ => UseKind::Borrow(Mutability::Not),
            },
            None => kind(self, &place),
        };
        uses.add(place, kind, self.range(expr));
        self.walk_indices(expr, uses);
        true
    }

    /// `expr` borrowed, or written (`Borrow(Mut)`).
    fn borrow(&mut self, expr: ExprId, m: Option<Mutability>, uses: &mut Uses<'_>) {
        let kind = match m {
            Some(m) => UseKind::Borrow(m),
            None => UseKind::Assign,
        };
        if !self.use_place(expr, |_, _| kind, uses) {
            self.walk(expr, uses);
        }
    }

    /// The receiver of a method or of a call of a value, dereferenced
    /// `derefs` times, then borrowed by `autoref` or used by value.
    fn adjusted(
        &mut self,
        expr: ExprId,
        (derefs, overloaded): (u32, Option<&OverloadedDeref>),
        autoref: Option<Mutability>,
        uses: &mut Uses<'_>,
    ) {
        // Method receiver adjustment stops at the first overloaded deref.
        let (derefs, autoref) = match overloaded {
            Some(o) => (o.step, Some(o.mutability)),
            None => (derefs, autoref),
        };
        let kind = |this: &mut Self, (binding, proj): &Place| match autoref {
            Some(m) => UseKind::Borrow(m),
            None => {
                let ty = this.capture_place_ty(*binding, proj);
                this.by_value(ty)
            }
        };
        if !self.use_place_deref(expr, derefs, kind, uses) {
            self.walk(expr, uses);
        }
    }

    /// Whether `expr` is a `&mut` reference.
    fn is_mut_ref(&mut self, expr: ExprId) -> bool {
        let ty = self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        matches!(self.known(ty).kind(), TyKind::Ref(Mutability::Mut, _))
    }

    /// `expr`, a reference, passed on as a shared one: copied, or
    /// reborrowed (`&*r`) if it is a `&mut`.
    fn shared_ref(&mut self, expr: ExprId, uses: &mut Uses<'_>) {
        if self.is_mut_ref(expr) {
            self.adjusted(expr, (1, None), Some(Mutability::Not), uses);
        } else {
            self.consume(expr, uses);
        }
    }

    /// The uses of places in evaluating `expr` for its value.
    fn walk(&mut self, expr: ExprId, uses: &mut Uses<'_>) {
        let body = self.body;
        match &body.exprs[expr] {
            Expr::Pin(inner) => self.consume(*inner, uses),
            Expr::InlineAsm(asm) => {
                for output in asm.outputs.iter().filter_map(|(_, output)| *output) {
                    self.borrow(output, None, uses);
                }
                for (&operand, register) in
                    body.lists[asm.operands].iter().zip(asm.registers.iter())
                {
                    if register.input_only()
                        || asm
                            .outputs
                            .iter()
                            .any(|(index, _)| body.lists[asm.operands][*index as usize] == operand)
                    {
                        self.consume(operand, uses);
                    } else {
                        self.borrow(operand, None, uses);
                    }
                }
            }
            Expr::OffsetOf { .. } | Expr::Missing | Expr::Literal(_) | Expr::Continue { .. } => {}
            Expr::Path(Res::Local(_)) | Expr::Field { .. }
                if self.capture_place(expr).is_some() =>
            {
                self.consume(expr, uses);
            }
            Expr::Path(_) => {}
            Expr::Field { expr: base, .. } => self.walk(*base, uses),
            Expr::Index { .. } if self.capture_place(expr).is_some() => self.consume(expr, uses),
            Expr::Index { base, index } => {
                self.walk(*base, uses);
                self.consume(*index, uses);
            }
            Expr::Array(elements) => {
                for &e in self.body.lists[*elements].iter() {
                    self.consume(e, uses);
                }
            }
            Expr::Repeat { value, .. } => self.consume(*value, uses),
            Expr::Unary {
                op: flux_hir::UnaryOp::Deref,
                operand,
            } => {
                if self.capture_place(expr).is_some() {
                    self.consume(expr, uses);
                } else {
                    self.walk(*operand, uses);
                }
            }
            Expr::Unary { operand, .. } | Expr::Cast { expr: operand, .. } => {
                self.consume(*operand, uses);
            }
            Expr::Try { expr: operand } => self.consume(*operand, uses),
            Expr::Tuple(fields) => {
                for &f in self.body.lists[*fields].iter() {
                    self.consume(f, uses);
                }
            }
            Expr::Record { fields, spread, .. } => {
                for &(_, f) in self.body.lists[*fields].iter() {
                    self.consume(f, uses);
                }
                if let Some(spread) = spread {
                    self.walk_update_base(expr, *spread, &self.body.lists[*fields], uses);
                }
            }
            Expr::Block { stmts, tail, .. } => {
                for stmt in self.body.lists[*stmts].iter() {
                    match *stmt {
                        Stmt::Let {
                            pat,
                            init,
                            else_branch,
                            ..
                        } => {
                            if let Some(init) = init {
                                self.walk_let(pat, init, uses);
                            }
                            if let Some(else_branch) = else_branch {
                                self.walk(else_branch, uses);
                            }
                        }
                        Stmt::Expr { expr, .. } => self.consume(expr, uses),
                    }
                }
                if let Some(tail) = tail {
                    self.consume(*tail, uses);
                }
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.consume(*condition, uses);
                self.consume(*then_branch, uses);
                if let Some(e) = else_branch {
                    self.consume(*e, uses);
                }
            }
            Expr::Let { pat, expr: init } => self.walk_let(*pat, *init, uses),
            Expr::Match { scrutinee, arms } => {
                let pats: Vec<PatId> = self.body.lists[*arms].iter().map(|arm| arm.pat).collect();
                let place = self.scrutinee(*scrutinee, &pats, uses);
                for arm in self.body.lists[*arms].iter() {
                    if let Some(place) = &place {
                        self.walk_pat(arm.pat, place.clone(), uses);
                    }
                    if let Some(guard) = arm.guard {
                        self.consume(guard, uses);
                    }
                    self.consume(arm.body, uses);
                }
            }
            Expr::Loop { body: inner, .. } => self.consume(*inner, uses),
            Expr::Break { value, .. } | Expr::Return { value } => {
                if let Some(v) = value {
                    self.consume(*v, uses);
                }
            }
            Expr::Call { callee, args } => {
                match self.methods.get(expr).copied() {
                    Some(m) => {
                        let first = self
                            .overloaded_derefs
                            .get(expr)
                            .and_then(|s| s.first())
                            .copied();
                        self.adjusted(*callee, (m.derefs, first.as_ref()), m.autoref, uses)
                    }
                    // A function item or pointer, called by value: a
                    // local holding one is copied.
                    None => self.consume(*callee, uses),
                }
                for &arg in self.body.lists[*args].iter() {
                    self.consume(arg, uses);
                }
            }
            Expr::MethodCall { receiver, args, .. } => {
                let first = self
                    .overloaded_derefs
                    .get(expr)
                    .and_then(|s| s.first())
                    .copied();
                if let Some(m) = self.methods.get(expr).copied() {
                    self.adjusted(*receiver, (m.derefs, first.as_ref()), m.autoref, uses);
                } else {
                    self.consume(*receiver, uses);
                }
                for &arg in self.body.lists[*args].iter() {
                    self.consume(arg, uses);
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                let overloaded = self.overloads.get(expr).is_some();
                match op {
                    BinaryOp::Assign(_) => {
                        self.borrow(*lhs, None, uses);
                        self.consume(*rhs, uses);
                    }
                    // `PartialEq::eq(&a, &b)`.
                    BinaryOp::Cmp(_) if overloaded && self.compared_refs.get(expr).is_none() => {
                        self.borrow(*lhs, Some(Mutability::Not), uses);
                        self.borrow(*rhs, Some(Mutability::Not), uses);
                    }
                    // References compared are passed on as they are, but a
                    // `&mut` is reborrowed rather than moved: `&*a` for
                    // `==`, and `PartialOrd::lt(&a, &mut *b)`, as in rustc.
                    BinaryOp::Cmp(cmp) if self.compared_refs.get(expr).is_some() => {
                        let ordered = !matches!(cmp, flux_hir::CmpOp::Eq | flux_hir::CmpOp::Ne);
                        if ordered && self.is_mut_ref(*lhs) {
                            self.borrow(*lhs, Some(Mutability::Not), uses);
                            self.adjusted(*rhs, (1, None), Some(Mutability::Mut), uses);
                        } else {
                            self.shared_ref(*lhs, uses);
                            self.shared_ref(*rhs, uses);
                        }
                    }
                    _ => {
                        self.consume(*lhs, uses);
                        self.consume(*rhs, uses);
                    }
                }
            }
            Expr::Ref {
                mutable,
                expr: inner,
            }
            | Expr::RawRef {
                mutable,
                expr: inner,
            } => {
                let m = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                self.borrow(*inner, Some(m), uses);
            }
            Expr::Closure { .. } => {
                // Analyzed already: what it captures from outside this
                // closure, it uses as it captures it.
                let captures = self
                    .closure_infos
                    .get(&expr)
                    .map(|info| info.captures.clone())
                    .unwrap_or_default();
                for capture in captures.iter() {
                    let kind = match capture.mode {
                        CaptureMode::ByRef(m) => UseKind::Borrow(m),
                        CaptureMode::Unique => UseKind::Unique,
                        CaptureMode::ByValue if self.is_copy_ty(capture.ty) => UseKind::Copy,
                        CaptureMode::ByValue => UseKind::Move,
                    };
                    let range = capture.range;
                    uses.add((capture.binding, capture.projection.to_vec()), kind, range);
                }
            }
        }
    }

    /// The base of struct update `expr`: of a place, only the fields that
    /// `listed` does not give are used.
    fn walk_update_base(
        &mut self,
        expr: ExprId,
        base: ExprId,
        listed: &[(Symbol, ExprId)],
        uses: &mut Uses<'_>,
    ) {
        let ty = self.expr_types.get(expr).copied().unwrap_or(Ty::ERROR);
        let (Some((place, None)), TyKind::Adt(adt, _)) =
            (self.capture_place_in(base), self.known(ty).kind())
        else {
            return self.consume(base, uses);
        };
        let items = self.items;
        let range = self.range(base);
        for (i, field) in items.structs[adt.strukt]
            .variant(0)
            .fields
            .iter()
            .enumerate()
        {
            if listed.iter().all(|&(name, _)| name != field.name) {
                let mut place = place.clone();
                place.1.push(CaptureProj::Field(i as u32));
                let ty = self.capture_place_ty(place.0, &place.1);
                let kind = self.by_value(ty);
                uses.add(place, kind, range);
            }
        }
    }

    /// `let pat = init`: a place matched by the pattern, or a value.
    fn walk_let(&mut self, pat: PatId, init: ExprId, uses: &mut Uses<'_>) {
        if let Some(place) = self.scrutinee(init, &[pat], uses) {
            self.walk_pat(pat, place, uses);
        }
    }

    /// The place `expr` denotes, for patterns `pats` to match, which
    /// decide how it is used; or its uses, if it is not such a place.
    ///
    /// An element of an array or slice is no place a closure captures
    /// (see [`Self::use_place`]): the place indexed is borrowed, whether
    /// the patterns read it or not (`let _ = a[i]` too), and mutably if
    /// they bind `ref mut`, as rustc checks such a scrutinee as a place to
    /// change.
    fn scrutinee(&mut self, expr: ExprId, pats: &[PatId], uses: &mut Uses<'_>) -> Option<Place> {
        match self.capture_place_in(expr) {
            Some((place, None)) if self.reborrows.get(expr).is_none() => Some(place),
            Some((_, Some(_))) if self.reborrows.get(expr).is_none() => {
                let body = self.body;
                let ref_mut = pats.iter().any(|&p| has_ref_mut(body, p));
                let m = if ref_mut {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                self.use_place(expr, |_, _| UseKind::Borrow(m), uses);
                None
            }
            _ => {
                self.consume(expr, uses);
                None
            }
        }
    }

    /// Matching `place` with `pat`: what its bindings bind and what its
    /// tests read. The fields of an enum are not captured apart from it if
    /// its discriminant is read, as in rustc.
    fn walk_pat(&mut self, pat: PatId, place: Place, uses: &mut Uses<'_>) {
        let body = self.body;
        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
        let (binding, mut proj) = place;
        let derefs = self.pat_derefs.get(pat).copied().unwrap_or(0);
        proj.extend((0..derefs).map(|_| CaptureProj::Deref));
        let place = (binding, proj);
        let resolved = self.resolved_patterns.get(pat).cloned();
        match resolved.as_ref().unwrap_or(&body.pats[pat]) {
            Pat::ProjectedVariant { .. } => unreachable!("pattern checked before capture analysis"),
            Pat::Missing | Pat::Wild => {}
            Pat::Bind { sub, .. } => {
                self.bind_use(pat, place.clone(), range, uses);
                if let Some(sub) = sub {
                    self.walk_pat(*sub, place, uses);
                }
            }
            // Elements are not captured apart from their array.
            Pat::Slice {
                prefix,
                slice,
                suffix,
            } => {
                // A slice's length is read, unless any length matches.
                let ty = self.pat_types.get(pat).copied().unwrap_or(Ty::ERROR);
                let any_len = prefix.is_empty() && suffix.is_empty() && slice.is_some();
                if let TyKind::Slice(_) = self.shallow(ty).kind()
                    && !any_len
                {
                    uses.add(place.clone(), UseKind::Borrow(Mutability::Not), range);
                }
                for &p in self.body.lists[*prefix]
                    .iter()
                    .chain(slice.iter())
                    .chain(self.body.lists[*suffix].iter())
                {
                    self.walk_pat_whole(p, &place, false, uses);
                }
            }
            Pat::Tuple { pats, rest } => {
                let count = self.place_field_count(&place);
                for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                    let mut field = place.clone();
                    field.1.push(CaptureProj::Field(i));
                    self.walk_pat(p, field, uses);
                }
            }
            Pat::TupleStruct {
                strukt, pats, rest, ..
            } => {
                if self.has_discriminant(*strukt) {
                    uses.add(place.clone(), UseKind::Borrow(Mutability::Not), range);
                    for &p in self.body.lists[*pats].iter() {
                        self.walk_pat_whole(p, &place, false, uses);
                    }
                } else {
                    let count = self.place_field_count(&place);
                    for (i, p) in positions(&self.body.lists[*pats], *rest, count) {
                        let mut field = place.clone();
                        field.1.push(CaptureProj::Field(i));
                        self.walk_pat(p, field, uses);
                    }
                }
            }
            Pat::Record {
                strukt,
                variant,
                fields,
                ..
            } => {
                if self.has_discriminant(*strukt) {
                    uses.add(place.clone(), UseKind::Borrow(Mutability::Not), range);
                    for &(_, p) in self.body.lists[*fields].iter() {
                        self.walk_pat_whole(p, &place, false, uses);
                    }
                } else {
                    for &(name, p) in self.body.lists[*fields].iter() {
                        let Some(i) = field_index(self.items, *strukt, *variant, name) else {
                            continue;
                        };
                        let mut field = place.clone();
                        field.1.push(CaptureProj::Field(i));
                        self.walk_pat(p, field, uses);
                    }
                }
            }
            Pat::Unit(strukt, _) => {
                if self.has_discriminant(*strukt) {
                    uses.add(place, UseKind::Borrow(Mutability::Not), range);
                }
            }
            Pat::Expr(_) | Pat::Range { .. } => {
                uses.add(place, UseKind::Borrow(Mutability::Not), range);
            }
            Pat::Or(alternatives) => {
                for &alt in self.body.lists[*alternatives].iter() {
                    self.walk_pat(alt, place.clone(), uses);
                }
            }
            Pat::Ref { pat: inner, .. } => {
                let mut deref = place;
                deref.1.push(CaptureProj::Deref);
                self.walk_pat(*inner, deref, uses);
            }
        }
    }

    /// Whether matching a variant of `strukt` reads which one it is.
    fn has_discriminant(&self, strukt: StructId) -> bool {
        let data = &self.items.structs[strukt];
        data.is_enum()
            && (data.variant_count() != 1
                || self.items.externally_non_exhaustive(strukt, self.module))
    }

    /// A pattern inside an enum's variant at `place`: its uses are of
    /// the whole enum; `behind` a reference if it goes through one there.
    fn walk_pat_whole(&mut self, pat: PatId, place: &Place, behind: bool, uses: &mut Uses<'_>) {
        let body = self.body;
        let behind = behind || self.pat_derefs.get(pat).is_some_and(|&derefs| derefs > 0);
        let range = self.source_map.pats.get(pat).copied().unwrap_or_default();
        let resolved = self.resolved_patterns.get(pat).cloned();
        match resolved.as_ref().unwrap_or(&body.pats[pat]) {
            Pat::Missing | Pat::Wild => {}
            Pat::Bind { binding, sub } => {
                let kind = match self.pat_refs.get(pat) {
                    // What a `&mut` in the enum refers to.
                    Some(Mutability::Mut) if behind => UseKind::Unique,
                    Some(&m) => UseKind::Borrow(m),
                    None => {
                        let ty = self.known_binding_ty(*binding);
                        if self.is_copy_ty(ty) {
                            UseKind::Copy
                        } else {
                            UseKind::Move
                        }
                    }
                };
                uses.add(place.clone(), kind, range);
                if let Some(sub) = sub {
                    self.walk_pat_whole(*sub, place, behind, uses);
                }
            }
            Pat::Expr(_) | Pat::Range { .. } | Pat::Unit(..) => {
                uses.add(place.clone(), UseKind::Borrow(Mutability::Not), range);
            }
            other => {
                let behind = behind || matches!(other, Pat::Ref { .. });
                for child in other.children(&body.lists) {
                    self.walk_pat_whole(child, place, behind, uses);
                }
            }
        }
    }

    /// A binding binding `place`: a borrow of it, or its value.
    fn bind_use(&mut self, pat: PatId, place: Place, range: TextRange, uses: &mut Uses<'_>) {
        let kind = match self.pat_refs.get(pat) {
            Some(&m) => UseKind::Borrow(m),
            None => {
                let ty = self.capture_place_ty(place.0, &place.1);
                if self.is_copy_ty(ty) {
                    UseKind::Copy
                } else {
                    UseKind::Move
                }
            }
        };
        uses.add(place, kind, range);
    }

    fn place_field_count(&mut self, place: &Place) -> usize {
        let ty = self.capture_place_ty(place.0, &place.1);
        flux_solve::variant_fields(self.sigs, ty, 0).map_or(0, <[Ty]>::len)
    }

    /// For the solver: whether `pred`, on a closure's type, holds: a
    /// `Fn`-family trait by its kind and signature, `Copy` and `Clone`
    /// by what it captures, once that is known.
    pub(super) fn select_closure(&mut self, pred: Predicate) -> super::solve::Selection {
        use super::solve::Selection as ClosureSelection;
        let TyKind::Closure(_, args) = self.shallow(pred.self_ty).kind() else {
            return ClosureSelection::Unmet;
        };
        let closure = self.shallow(pred.self_ty);
        match flux_solve::traits::closure_goal(self.items, pred.trait_ref.trait_, args) {
            flux_solve::traits::ClosureGoal::Fn(kind, _) => {
                let params = pred.trait_ref.args.first().copied().unwrap_or(Ty::ERROR);
                if self.select_closure_fn(closure, kind, params) {
                    ClosureSelection::Met(Vec::new())
                } else {
                    ClosureSelection::Unmet
                }
            }
            flux_solve::traits::ClosureGoal::Upvars(_) => {
                let upvars = self.shallow(ClosureArgs::split(args).upvars);
                match upvars.kind() {
                    TyKind::Tuple(list) => {
                        let trait_ref = pred.trait_ref;
                        ClosureSelection::Met(
                            list.iter()
                                .map(|&ty| Predicate {
                                    self_ty: ty,
                                    trait_ref,
                                })
                                .collect(),
                        )
                    }
                    _ => ClosureSelection::Ambiguous,
                }
            }
            flux_solve::traits::ClosureGoal::No => ClosureSelection::Unmet,
        }
    }
}

/// Inserts a capture of `place` in `mode`, merged with those of places
/// it contains or that contain it: the outermost place is captured, in
/// the strongest mode.
type PendingCapture = (Place, CaptureMode, TextRange, bool);

/// Captures of different bindings cannot overlap. Keep their merge searches
/// separate and retain first-use order without searching a growing binding list.
#[derive(Default)]
struct PendingCaptures {
    bindings: FxHashMap<BindingId, usize>,
    groups: Vec<Vec<PendingCapture>>,
}

impl PendingCaptures {
    fn insert(
        &mut self,
        capture: PendingCapture,
        reborrows_mut: impl FnMut(&Place, usize) -> bool,
    ) {
        let next = self.groups.len();
        let index = *self.bindings.entry(capture.0.0).or_insert(next);
        if index == next {
            self.groups.push(Vec::new());
        }
        let group = &mut self.groups[index];
        insert_capture(group, capture, reborrows_mut);
    }

    /// Grouped by binding in first-use order, then by field within each
    /// binding, preserving the order of captures with equal field paths.
    fn ordered(mut self) -> Vec<PendingCapture> {
        for group in &mut self.groups {
            group.sort_by(|((_, a), ..), ((_, b), ..)| {
                let fields = |p: &CaptureProj| match p {
                    CaptureProj::Field(i) => Some(*i),
                    CaptureProj::Deref => None,
                };
                a.iter()
                    .filter_map(fields)
                    .zip(b.iter().filter_map(fields))
                    .find_map(|(a, b)| (a != b).then(|| a.cmp(&b)))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        self.groups.into_iter().flatten().collect()
    }
}

fn insert_capture(
    captures: &mut Vec<PendingCapture>,
    new: PendingCapture,
    mut reborrows_mut: impl FnMut(&Place, usize) -> bool,
) {
    let is_prefix = |a: &Place, b: &Place| {
        #[cfg(test)]
        tests::PREFIX_COMPARISONS.with(|count| count.set(count.get() + 1));
        a.0 == b.0 && b.1.starts_with(&a.1)
    };
    // The stronger of two uses decides, and where it is reported.
    let mut merge = |into: &mut PendingCapture, other: &PendingCapture| {
        // Borrowing through an owned `&mut` needs exclusive access to the
        // reference, not permission to replace its binding. A shared use of
        // that reference can shorten the captured place to this ancestor.
        let mode = if other.1 == CaptureMode::ByRef(Mutability::Mut)
            && reborrows_mut(&other.0, into.0.1.len())
        {
            CaptureMode::Unique
        } else {
            other.1
        };
        if mode.rank() > into.1.rank() {
            into.1 = mode;
            into.2 = other.2;
            into.3 = other.3;
        }
    };
    if let Some(c) = captures.iter_mut().find(|c| is_prefix(&c.0, &new.0)) {
        merge(c, &new);
        return;
    }
    let mut new = new;
    let mut at = None;
    let mut i = 0;
    while i < captures.len() {
        if is_prefix(&new.0, &captures[i].0) {
            let old = captures.remove(i);
            // The first use comes first.
            if old.2.start() < new.2.start() && old.1.rank() >= new.1.rank() {
                new.2 = old.2;
                new.3 = old.3;
            }
            merge(&mut new, &old);
            at.get_or_insert(i);
        } else {
            i += 1;
        }
    }
    let at = at.unwrap_or(captures.len());
    captures.insert(at, new);
}

/// Whether `pat` has a `ref mut` binding.
fn has_ref_mut(body: &flux_hir::Body, pat: PatId) -> bool {
    match &body.pats[pat] {
        Pat::Bind { binding, sub } => {
            body.bindings[*binding].by_ref == Some(true)
                || sub.is_some_and(|sub| has_ref_mut(body, sub))
        }
        other => other.children(&body.lists).any(|p| has_ref_mut(body, p)),
    }
}

/// The patterns of a tuple pattern with the fields they match.
fn positions(pats: &[PatId], rest: Option<u32>, count: usize) -> Vec<(u32, PatId)> {
    pats.iter()
        .enumerate()
        .map(|(i, &p)| {
            let index = match rest {
                Some(rest) if i >= rest as usize => count.saturating_sub(pats.len() - i),
                _ => i,
            };
            (index as u32, p)
        })
        .collect()
}

fn field_index(
    items: &flux_hir::ItemTree,
    strukt: StructId,
    variant: u32,
    name: Symbol,
) -> Option<u32> {
    items.structs[strukt]
        .variant(variant)
        .field(name)
        .map(|(i, _)| i as u32)
}

fn pat_bindings_into(body: &flux_hir::Body, pat: PatId, out: &mut FxHashSet<BindingId>) {
    if let Pat::Bind { binding, .. } = body.pats[pat] {
        out.insert(binding);
    }
    for child in body.pats[pat].children(&body.lists) {
        pat_bindings_into(body, child, out);
    }
}

/// Every binding the patterns in `expr` bind, nested closures' included.
fn expr_bindings(body: &flux_hir::Body, expr: ExprId, out: &mut FxHashSet<BindingId>) {
    let mut stack = vec![expr];
    while let Some(e) = stack.pop() {
        match &body.exprs[e] {
            Expr::OffsetOf { .. }
            | Expr::Missing
            | Expr::Literal(_)
            | Expr::Path(_)
            | Expr::Continue { .. } => {}
            Expr::Tuple(list) | Expr::Array(list) => {
                stack.extend(body.lists[*list].iter().copied())
            }
            Expr::InlineAsm(asm) => {
                stack.extend(body.lists[asm.operands].iter().copied());
                stack.extend(asm.outputs.iter().filter_map(|(_, expr)| *expr));
            }
            Expr::Pin(inner) => stack.push(*inner),
            Expr::Repeat { value, .. } => stack.push(*value),
            Expr::Index { base, index } => {
                stack.push(*base);
                stack.push(*index);
            }
            Expr::Block { stmts, tail, .. } => {
                for stmt in body.lists[*stmts].iter() {
                    match *stmt {
                        Stmt::Let {
                            pat,
                            init,
                            else_branch,
                            ..
                        } => {
                            pat_bindings_into(body, pat, out);
                            stack.extend(init);
                            stack.extend(else_branch);
                        }
                        Stmt::Expr { expr, .. } => stack.push(expr),
                    }
                }
                stack.extend(*tail);
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(*condition);
                stack.push(*then_branch);
                stack.extend(*else_branch);
            }
            Expr::Let { pat, expr } => {
                pat_bindings_into(body, *pat, out);
                stack.push(*expr);
            }
            Expr::Match { scrutinee, arms } => {
                stack.push(*scrutinee);
                for arm in body.lists[*arms].iter() {
                    pat_bindings_into(body, arm.pat, out);
                    stack.extend(arm.guard);
                    stack.push(arm.body);
                }
            }
            Expr::Loop { body: inner, .. } => stack.push(*inner),
            Expr::Break { value, .. } | Expr::Return { value } => stack.extend(*value),
            Expr::Call { callee, args } => {
                stack.push(*callee);
                stack.extend(body.lists[*args].iter().copied());
            }
            Expr::MethodCall { receiver, args, .. } => {
                stack.push(*receiver);
                stack.extend(body.lists[*args].iter().copied());
            }
            Expr::Unary { operand, .. } => stack.push(*operand),
            Expr::Binary { lhs, rhs, .. } => {
                stack.push(*lhs);
                stack.push(*rhs);
            }
            Expr::Cast { expr, .. }
            | Expr::Try { expr }
            | Expr::Field { expr, .. }
            | Expr::Ref { expr, .. }
            | Expr::RawRef { expr, .. } => stack.push(*expr),
            Expr::Record { fields, spread, .. } => {
                stack.extend(body.lists[*fields].iter().map(|&(_, f)| f));
                stack.extend(*spread);
            }
            Expr::Closure {
                params, body: b, ..
            } => {
                for &p in body.lists[*params].iter() {
                    pat_bindings_into(body, p, out);
                }
                stack.push(*b);
            }
        }
    }
}

/// Where a captured place stops short of its expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// At an index: the place is the array or slice.
    Indexed,
    /// At an overloaded dereference, which borrows its base so.
    Overloaded(Mutability),
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static PREFIX_COMPARISONS: std::cell::Cell<usize> = const {
            std::cell::Cell::new(0)
        };
    }

    #[test]
    fn capture_merge_work_is_linear_across_bindings() {
        let n = 20_000;
        PREFIX_COMPARISONS.set(0);
        let mut captures = PendingCaptures::default();
        for pass in 0..4 {
            for i in (0..n).rev() {
                captures.insert(
                    (
                        (BindingId::from_raw(i), Vec::new()),
                        if pass == 3 {
                            CaptureMode::ByRef(Mutability::Mut)
                        } else {
                            CaptureMode::ByRef(Mutability::Not)
                        },
                        TextRange::default(),
                        pass == 3,
                    ),
                    |_, _| false,
                );
            }
        }
        // Each repeated use searches only its binding's single capture;
        // a global capture list would examine quadratically many entries.
        assert_eq!(PREFIX_COMPARISONS.get(), 3 * n as usize);
        let ordered = captures.ordered();
        assert_eq!(ordered.len(), n as usize);
        for (capture, binding) in ordered.iter().zip((0..n).rev()) {
            assert_eq!(capture.0.0, BindingId::from_raw(binding));
            assert_eq!(capture.1, CaptureMode::ByRef(Mutability::Mut));
            assert!(capture.3);
        }
    }

    #[test]
    fn capture_groups_preserve_order_and_prefix_merging() {
        let mut captures = PendingCaptures::default();
        let a = BindingId::from_raw(7);
        let b = BindingId::from_raw(2);
        let shared = CaptureMode::ByRef(Mutability::Not);
        let mutable = CaptureMode::ByRef(Mutability::Mut);
        let range = TextRange::default();
        captures.insert(
            ((a, vec![CaptureProj::Field(2)]), shared, range, false),
            |_, _| false,
        );
        captures.insert(
            ((b, vec![CaptureProj::Field(1)]), mutable, range, true),
            |_, _| false,
        );
        captures.insert(
            ((a, vec![CaptureProj::Field(0)]), shared, range, false),
            |_, _| false,
        );
        captures.insert(((b, vec![]), shared, range, false), |_, _| false);
        let ordered = captures.ordered();
        assert_eq!(
            ordered,
            vec![
                ((a, vec![CaptureProj::Field(0)]), shared, range, false),
                ((a, vec![CaptureProj::Field(2)]), shared, range, false),
                ((b, vec![]), mutable, range, true),
            ]
        );
    }
}
