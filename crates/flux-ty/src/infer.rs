//! Type inference for one body.

mod closure;
mod coerce;
mod deferred;
mod finish;
mod method;
mod ops;
mod pat;
mod regions_body;
mod solve;
mod unify;

use rustc_hash::{FxHashMap, FxHashSet};

use flux_arena::ArenaMap;
use flux_hir::{
    ArithOp, AssocItem, BinaryOp, Binding, BindingId, Body, BodySourceMap, CmpOp, ConstId,
    Diagnostic, Expr, ExprId, FunctionId, Generics, ItemTree, LifetimeRef, Literal, LogicOp,
    LoopSource, Pat, PatId, RecordTarget, Res, SegmentArgs, Stmt, StructId, StructKind, TypeRefId,
    UnaryOp, VariantPatternFields,
};
use flux_intern::Symbol;
use flux_solve::traits::{elaborate, predicates_of};
use flux_syntax::TextRange;

use crate::resolve::resolve_or_report_with;
use crate::traits::Predicate;
use crate::ty::{FloatTy, InferVar, IntTy, Mutability, Ty, TyKind};
use crate::{
    ConstInstance, DeferredAutoTrait, FnSig, Instance, Signatures, TypeScope, function_name,
    generic_names, impl_target, self_ty, wrong_arg_count,
};
pub use closure::{Capture, CaptureMode, CaptureProj, ClosureInfo};

use solve::{CallSite, Obligation};

/// The types of one body.
#[derive(Debug, Clone)]
pub struct InferenceResult {
    /// Unfulfilled goals prevent native compilation and metadata publication.
    pub deferred_auto_traits: Vec<DeferredAutoTrait>,
    /// The type of every expression, except the callee of a direct call
    /// (`f` in `f(x)`), which has no value of its own.
    pub expr_types: ArenaMap<Expr, Ty>,
    /// The destination types of expressions coerced from `!`.
    pub never_coercions: ArenaMap<Expr, Ty>,
    pub binding_types: ArenaMap<Binding, Ty>,
    /// The field each `Field` expression reads, by index.
    pub field_indices: ArenaMap<Expr, u32>,
    /// Variants named through a normalized associated type, indexed by the value expression.
    pub associated_variants: ArenaMap<Expr, (StructId, u32)>,
    /// Ordinary constructor patterns selected after normalizing a type alias.
    pub resolved_patterns: ArenaMap<Pat, Pat>,
    pub offsets: ArenaMap<Expr, (Ty, Box<[u32]>)>,
    /// How many references a `Field` or `Index` expression's base is
    /// dereferenced through first: one for `r.a` with `r: &S`, or `r[0]`
    /// with `r: &[i32]`. Also records callable-pointer autoderefs at a `Call`.
    pub field_derefs: ArenaMap<Expr, u32>,
    /// Indexing expressions whose base, an array, is borrowed and unsized
    /// to a slice for `Index::index` (`a[1..3]`), past the dereferences
    /// in `field_derefs`.
    pub unsized_indices: ArenaMap<Expr, ()>,
    /// The method each `MethodCall` calls, and how its receiver is passed.
    pub methods: ArenaMap<Expr, Method>,
    /// Reference expressions that are reborrowed where they are
    /// used, rather than moved: `&*r` or `&mut *r` with this mutability.
    /// rustc does this where a reference is expected.
    pub reborrows: ArenaMap<Expr, Mutability>,
    /// Of `reborrows`, those that go through more than one reference,
    /// with how many: `&**r` (2) for a `&&T` where a `&T` is expected,
    /// rustc's deref coercion.
    pub deref_coercions: ArenaMap<Expr, u32>,
    /// The dereferences among an expression's that call
    /// `Deref::deref` or `DerefMut::deref_mut` rather than going through
    /// a reference: of a `Field` or `Index` expression's base (counted in
    /// `field_derefs`), a `MethodCall`'s receiver (in its [`Method`]),
    /// or the operand of `*`, itself one.
    pub overloaded_derefs: ArenaMap<Expr, Vec<OverloadedDeref>>,
    /// The same for the dereferences of a deref coercion
    /// (`deref_coercions`): `&w` where a `&W::Target` is expected.
    pub coercion_derefs: ArenaMap<Expr, Vec<OverloadedDeref>>,
    /// Expressions of a function item's type that coerce to a function
    /// pointer where they are used: `let f: fn(i32) -> i32 = double;`.
    pub reified: ArenaMap<Expr, Ty>,
    /// The function each call calls, with its generic arguments: at the
    /// callee `Path`, or the `MethodCall`. Not always the path's: of the
    /// associated functions of a generic struct with one name, the one
    /// for the type it is called on.
    pub calls: ArenaMap<Expr, Instance>,
    /// Written function type arguments, indexed in the full generic argument list.
    pub call_regions: ArenaMap<Expr, crate::regions::TypeArgRegions>,
    /// The owner argument regions at a trait associated constant use.
    pub const_arg_regions: ArenaMap<Expr, crate::regions::TypeArgRegions>,
    /// The slots of constructors' types as their paths' generic arguments
    /// write them: `S<'a, T>` for `S::<'a, T> { .. }`, `S::<'a, T>(x)` (at
    /// the call) and `E::<'a, T>::A`. The value has exactly that type,
    /// which the borrow checker relates invariantly before it is moved on.
    pub expr_regions: ArenaMap<Expr, Box<[crate::regions::Region]>>,
    /// The trait method each operator on a type other than the integers
    /// and `bool` calls: `Add::add` for `a + b`, `PartialEq::eq` for
    /// `a == b`, `PartialOrd::lt` for `a < b`, `AddAssign::add_assign`
    /// for `a += b`, `Neg::neg` for `-a`.
    pub overloads: ArenaMap<Expr, Instance>,
    /// The associated constant each path to one of a trait or a generic
    /// `impl` block names (`T::N`, `<S as Tr>::N`, `Self::N`), with its
    /// owner's generic arguments. Paths to other constants name them
    /// alone.
    pub consts: ArenaMap<Expr, ConstInstance>,
    /// Comparisons of references, `&a == &b` or `&a < &b`, whose operands
    /// are passed as they are: `PartialEq::eq::<A, B>(a, b)`, as `core`'s
    /// impls for references would.
    pub compared_refs: ArenaMap<Expr, ()>,
    /// The conversion of the error each `?` on a `Result` returns,
    /// `From::from::<F, E>`, where the function's error type `F` is not
    /// `E` itself.
    pub try_conversions: ArenaMap<Expr, Instance>,
    /// The type of the value each pattern matches, after the references
    /// it sees through.
    pub pat_types: ArenaMap<Pat, Ty>,
    /// Resolved local annotations and their region slots, before pattern dereferencing.
    pub let_regions: ArenaMap<Pat, (Ty, Box<[crate::regions::Region]>)>,
    /// Slots that do not introduce a new elided lifetime in a closure parameter.
    pub closure_context_regions: ArenaMap<Pat, Box<[u32]>>,
    /// How many references a pattern that is not a binding sees through
    /// before it matches: one for `Some(x)` matching a `&Option<i32>`.
    pub pat_derefs: ArenaMap<Pat, u32>,
    /// Binding patterns that borrow what they match. Alternatives can bind
    /// the same local by value or by reference while producing the same type.
    pub pat_refs: ArenaMap<Pat, Mutability>,
    /// The checks of the body's patterns wait for the values of the
    /// constants its patterns name: [`crate::check_deferred_patterns`].
    pub deferred_pats: bool,
    /// Expressions of type `&[T; N]` or `&mut [T; N]` used where a slice
    /// is expected, with the type they become (`&[T]`), after the
    /// reborrow in `reborrows` if there is one: rustc's unsizing
    /// coercion.
    pub unsizes: ArenaMap<Expr, Ty>,
    /// The constants array lengths in the body name whose values were
    /// not known: the body is inferred again once they are.
    pub missing_lens: Vec<ConstId>,
    /// The types of the anonymous constants of the const generic
    /// arguments in the body, found from their parameters
    /// ([`Signatures::arg_tys`]): it is inferred again once they are
    /// known.
    pub new_arg_tys: Vec<(ConstId, Ty)>,
    /// The const parameter each path to one is (`N`), a
    /// [`TyKind::Param`].
    pub const_params: ArenaMap<Expr, Ty>,
    /// What each closure expression captures, and its kind. A call of a
    /// value (`f(x)`, a closure or a type parameter) is in `methods`
    /// and `calls` as a call of its `Fn`-family trait's method, with the
    /// arguments as a tuple.
    pub closures: ArenaMap<Expr, ClosureInfo>,
    /// The hidden type of each of the function's opaque types (the `impl
    /// Trait`s of its return type), by index: what its body returns.
    pub opaques: Vec<Ty>,
    pub diagnostics: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    pub(crate) used_lints: bool,
}

/// A dereference through `Deref::deref`, or `DerefMut::deref_mut` if
/// `mutability` is `Mut`: the `step`th of an expression's dereferences
/// (from 0, outermost first), of a value of type `ty` to its `target`,
/// as rustc's overloaded deref adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverloadedDeref {
    pub step: u32,
    pub mutability: Mutability,
    pub ty: Ty,
    pub target: Ty,
}

/// How a binding binds what it matches, unless it says otherwise: by
/// value, or once a pattern has seen through a reference, by reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingMode {
    Move,
    Ref(Mutability),
}

/// A resolved method call: the receiver is dereferenced `derefs` times,
/// then borrowed (`autoref`) or passed by value, and the reference to an
/// array unsized to one to a slice if `unsize` (`arr.iter()`), as
/// rustc's probe does past the last dereference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    pub function: FunctionId,
    pub derefs: u32,
    pub autoref: Option<Mutability>,
    pub unsize: bool,
}

/// Infers the types of `function`'s body.
pub fn infer_body(
    items: &ItemTree,
    sigs: &Signatures,
    function: FunctionId,
    body: &Body,
    source_map: &BodySourceMap,
) -> InferenceResult {
    let _queries = flux_solve::remember_solver_queries(items, sigs);
    let sig = &sigs[function];
    let data = &items.functions[function];
    let owner = Owner {
        function: Some(function),
        closure_owner: crate::ClosureOwner::Function(function),
        module: data.loc.module,
        self_ty: self_ty(sigs, data.owner),
        generics: generic_names(items, data.owner, &data.generics),
        consts: crate::generic_consts(items, data.loc.module, data.owner, &data.generics),
        is_unsafe: data.is_unsafe,
        // `core`'s panics abort, which constant evaluation does not run.
        const_context: (data.is_const && !data.do_not_const_check).then_some(ConstContext::Fn),
        ret: sig.ret,
        param_env: elaborate(sigs, &predicates_of(items, sigs, function)),
        unsized_params: flux_solve::unsized_params(items, data.owner, &data.generics),
        env_projections: flux_solve::traits::projections_of(items, sigs, function),
        caller_projections: flux_solve::traits::caller_projections_of(items, sigs, function),
        self_trait: items
            .impl_of(function)
            .and_then(|imp| sigs.impl_traits.get(imp).copied()),
    };
    let mut ctx = Ctx::new(items, sigs, owner, body, source_map);
    let origin = data.def_range;
    ctx.hide_opaques(function);
    let ret = ctx.normalize_signature(sig.ret, origin);
    ctx.ret = ret;
    for (i, &pat) in body.lists[body.params].iter().enumerate() {
        let ty = sig.params.get(i).copied().unwrap_or(Ty::ERROR);
        let ty = ctx.normalize_signature(ty, origin);
        ctx.check_pat(pat, ty, false);
    }
    ctx.expect(body.root, ret);
    let ty = ctx.infer_expr(body.root);
    ctx.coerce(ty, ret, body.root);
    ctx.finish()
}

/// Infers the types of constant `konst`'s value.
pub fn infer_const(
    items: &ItemTree,
    sigs: &Signatures,
    konst: ConstId,
    body: &Body,
    source_map: &BodySourceMap,
) -> InferenceResult {
    let _queries = flux_solve::remember_solver_queries(items, sigs);
    let data = &items.consts[konst];
    let ret = sigs.consts[konst];
    // A discriminant's `Self` is its enum, which is not generic.
    let enum_ty = data
        .discriminant
        .map(|(strukt, _)| strukt)
        .or_else(|| data.anon.and_then(|a| a.self_adt))
        .map(|strukt| {
            let name = items.structs[strukt].name;
            Ty::adt(strukt, name, &[])
        });
    let owner = Owner {
        function: None,
        closure_owner: crate::ClosureOwner::Const(konst),
        module: data.loc.module,
        self_ty: enum_ty.or_else(|| self_ty(sigs, data.owner)),
        generics: generic_names(items, data.owner, &Generics::default()),
        consts: crate::generic_consts(items, data.loc.module, data.owner, &Generics::default()),
        is_unsafe: false,
        const_context: Some(if data.is_static.is_some() {
            ConstContext::Static
        } else {
            ConstContext::Const
        }),
        ret,
        param_env: elaborate(
            sigs,
            &flux_solve::traits::owner_predicates(items, sigs, data.owner),
        ),
        unsized_params: flux_solve::unsized_params(items, data.owner, &Generics::default()),
        env_projections: flux_solve::traits::owner_projections(items, sigs, data.owner),
        // Extend compatibility to impl initializers only. Trait defaults can
        // shadow declaration bounds differently; preserve that existing path.
        caller_projections: match data.owner {
            Some(flux_hir::Owner::Impl(_)) => {
                flux_solve::traits::caller_owner_projections_of(items, sigs, data.owner)
            }
            _ => Vec::new(),
        },
        self_trait: data
            .owner
            .and_then(flux_hir::Owner::as_impl)
            .and_then(|imp| sigs.impl_traits.get(imp).copied()),
    };
    let mut ctx = Ctx::new(items, sigs, owner, body, source_map);
    // What the constant's type needs is reported with it, not again in
    // its value, as rustc does; but the traits of its associated types
    // are needed again to normalize it, at the value.
    ctx.signature_wf(ret);
    if ret.has_aliases() {
        let range = ctx.range(body.root);
        ctx.require_alias_traits(ret, None, range);
    }
    let ret = ctx.normalize_signature(ret, data.def_range);
    ctx.expect(body.root, ret);
    let ty = ctx.infer_expr(body.root);
    ctx.coerce(ty, ret, body.root);
    let mut result = ctx.finish();
    if let Some(strukt) = data.anon.and_then(|a| a.self_adt)
        && result.diagnostics.is_empty()
    {
        check_field_const_dependencies(items, sigs, body, source_map, strukt, &mut result);
    }
    result
}

/// Materialized values and named storage require their types independently of
/// branch execution. An unused wildcard annotation creates no such storage.
fn check_field_const_dependencies(
    items: &ItemTree,
    sigs: &Signatures,
    body: &Body,
    source_map: &BodySourceMap,
    strukt: StructId,
    result: &mut InferenceResult,
) {
    let mut values: Vec<_> = result
        .expr_types
        .iter()
        .map(|(expr, &ty)| (ty, source_map.exprs.get(expr).copied().unwrap_or_default()))
        .collect();
    values.extend(result.binding_types.iter().map(|(_, &ty)| {
        (
            ty,
            source_map.exprs.get(body.root).copied().unwrap_or_default(),
        )
    }));
    for (expr, data) in body.exprs.iter() {
        if let Expr::Closure { params, .. } = data {
            values.extend(
                body.lists[*params]
                    .iter()
                    .filter_map(|&p| result.pat_types.get(p).copied())
                    .map(|ty| (ty, source_map.exprs.get(expr).copied().unwrap_or_default())),
            );
        }
    }
    // A metadata obligation exists for a null constructor even when it is
    // merely reified or occurs in an unexecuted branch.
    for (_, &ty) in result.expr_types.iter() {
        if let TyKind::FnDef(def) = ty.kind()
            && crate::const_dependencies::queries_pointer_metadata(items, def.function)
        {
            values.extend(def.args.iter().copied().map(|ty| {
                (
                    ty,
                    source_map.exprs.get(body.root).copied().unwrap_or_default(),
                )
            }));
        }
    }
    for (expr, instance) in result.calls.iter() {
        if crate::const_dependencies::queries_pointer_metadata(items, instance.function) {
            values.extend(
                instance
                    .args
                    .iter()
                    .copied()
                    .map(|ty| (ty, source_map.exprs.get(expr).copied().unwrap_or_default())),
            );
        }
    }
    for (ty, range) in values {
        let message = match crate::const_dependencies::stores_adt(items, sigs, ty, strukt) {
            Ok(false) => continue,
            Ok(true) => "cycle detected when resolving field constant storage or pointer metadata",
            Err(message) => message,
        };
        result.diagnostics.push(Diagnostic::new(range, message));
        break;
    }
}

/// Code evaluated at compile time, which may call only `const fn`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstContext {
    Const,
    Static,
    Fn,
}

impl std::fmt::Display for ConstContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ConstContext::Const => "constants",
            ConstContext::Static => "statics",
            ConstContext::Fn => "constant functions",
        })
    }
}

/// What a body belongs to, as far as inference cares.
struct Owner {
    /// The function whose body it is; `None` for a constant's.
    function: Option<FunctionId>,
    closure_owner: crate::ClosureOwner,
    module: flux_hir::ModuleId,
    self_ty: Option<Ty>,
    /// The generic parameters in scope, by index.
    generics: Vec<Symbol>,
    /// The types of those that are const parameters.
    consts: Vec<Option<Ty>>,
    is_unsafe: bool,
    /// Where only `const fn`s may be called.
    const_context: Option<ConstContext>,
    ret: Ty,
    /// The bounds in scope, with the supertraits they imply.
    param_env: Vec<Predicate>,
    /// Which generic parameters have no implicit `Sized` bound.
    unsized_params: Vec<bool>,
    /// What the bounds in scope say associated types are.
    env_projections: Vec<crate::Projection>,
    /// Equalities from caller proofs only, retaining owner provenance.
    caller_projections: Vec<crate::Projection>,
    /// In a trait's `impl` block, its trait.
    self_trait: Option<crate::TraitRef>,
}

impl<'a> Ctx<'a> {
    fn new(
        items: &'a ItemTree,
        sigs: &'a Signatures,
        owner: Owner,
        body: &'a Body,
        source_map: &'a BodySourceMap,
    ) -> Ctx<'a> {
        Ctx {
            items,
            sigs,
            self_ty: owner.self_ty,
            generics: owner.generics,
            const_params: owner.consts,
            const_param_uses: ArenaMap::new(),
            module: owner.module,
            owner_fn: owner.function,
            closure_owner: owner.closure_owner,
            const_context: owner.const_context,
            body,
            source_map,
            vars: Vec::new(),
            undo: Vec::new(),
            undo_floor: None,
            obligation_scratch: Vec::new(),
            stalled: solve::Stalled::default(),
            self_namespace: Default::default(),
            projection_scratch: Vec::new(),
            expr_types: ArenaMap::new(),
            never_coercions: ArenaMap::new(),
            binding_types: ArenaMap::new(),
            field_indices: ArenaMap::new(),
            associated_variants: ArenaMap::new(),
            resolved_patterns: ArenaMap::new(),
            offsets: ArenaMap::new(),
            field_derefs: ArenaMap::new(),
            unsized_indices: ArenaMap::new(),
            methods: ArenaMap::new(),
            reborrows: ArenaMap::new(),
            deref_coercions: ArenaMap::new(),
            overloaded_derefs: ArenaMap::new(),
            coercion_derefs: ArenaMap::new(),
            reified: ArenaMap::new(),
            calls: ArenaMap::new(),
            overloads: ArenaMap::new(),
            const_operators: ArenaMap::new(),
            consts: ArenaMap::new(),
            compared_refs: ArenaMap::new(),
            try_conversions: ArenaMap::new(),
            pat_types: ArenaMap::new(),
            let_annotations: ArenaMap::new(),
            type_modules: ArenaMap::new(),
            body_aliases: ArenaMap::new(),
            pat_derefs: ArenaMap::new(),
            pat_refs: ArenaMap::new(),
            mode_errors: Vec::new(),
            negated_pats: FxHashSet::default(),
            const_pats: FxHashSet::default(),
            expected: ArenaMap::new(),
            loops: ArenaMap::new(),
            reported_vars: FxHashSet::default(),
            uninit_bindings: FxHashSet::default(),
            tainted: false,
            unsafe_depth: u32::from(owner.is_unsafe),
            union_write: None,
            ret: owner.ret,
            param_env: owner.param_env,
            unsized_params: owner.unsized_params,
            env_projections: owner.env_projections.into(),
            caller_projections: owner.caller_projections.into(),
            self_trait: owner.self_trait,
            projections: Vec::new(),
            registered_impl_projections: FxHashSet::default(),
            registered_impl_predicates: FxHashSet::default(),
            definite_impl_projection_checks: FxHashMap::default(),
            normalizing: Vec::new(),
            register_normalize_predicates: true,
            obligations: Vec::new(),
            deferred_auto_traits: Vec::new(),
            auto_trait_paths: Vec::new(),
            auto_trait_proofs: Default::default(),
            reported_unmet: FxHashSet::default(),
            written_wf: FxHashSet::default(),
            signature_wf: FxHashSet::default(),
            deferred: Vec::new(),
            pending_try_returns: Vec::new(),
            try_outputs: Vec::new(),
            diverging_match_outputs: Vec::new(),
            unsizes: ArenaMap::new(),
            lens: crate::ArrayLens::new(&sigs.array_lens, &sigs.arg_tys),
            closures: Vec::new(),
            closure_calls: Vec::new(),
            kind_requirements: Vec::new(),
            closure_hints: ArenaMap::new(),
            mismatched_closures: FxHashSet::default(),
            hinted_closures: FxHashSet::default(),
            async_once_only: FxHashSet::default(),
            closure_infos: Default::default(),
            closure_locals: Vec::new(),
            plain_let: false,
            diverges: false,
            unit_matches: FxHashSet::default(),
            coerced_tuples: FxHashSet::default(),
            reified_closures: Vec::new(),
            inferred_closure_pointers: FxHashSet::default(),
            inferred_item_pointers: FxHashMap::default(),
            own_opaques: Vec::new(),
            own_opaque_args: &[],
            diagnostics: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// The type of `c"..."`: `&'static CStr`.
pub fn c_str_ref() -> Ty {
    Ty::new(TyKind::Ref(Mutability::Not, Ty::new(TyKind::CStr)))
}

/// The methods with the name probed that types have through traits.
type TraitMethods = FxHashMap<Ty, Vec<(FunctionId, Option<crate::TraitRef>)>>;

type SelfNamespace = (Vec<Predicate>, Vec<(crate::TraitRef, Symbol, Ty)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarValue {
    Unknown {
        /// Created for an unsuffixed integer literal: unifies only with
        /// integer types, and defaults to `i32`.
        int: bool,
        float: bool,
        /// Fed a `!` by coercion: falls back to `!` if nothing else
        /// constrains it.
        diverging: bool,
    },
    Known(Ty),
    Link(InferVar),
}

#[derive(Debug, Clone, Copy)]
struct LoopState {
    ty: Ty,
    broken: bool,
    source: LoopSource,
}

/// Residual accepted by the return type of the innermost function or closure.
#[derive(Debug, Clone, Copy)]
enum TryResidual {
    Option,
    Result(Ty),
    Break(Ty),
}

/// A check that needs the final types.
#[derive(Debug, Clone, Copy)]
enum Deferred {
    OpaqueBorrow {
        expr: ExprId,
        actual: Ty,
        expected: Ty,
        source: Ty,
    },
    RepeatCopy {
        value: ExprId,
        elem: Ty,
        len: Ty,
    },
    InlineAsm {
        expr: ExprId,
    },
    FloatLiteral {
        expr: ExprId,
        text: Symbol,
    },
    IntLiteral {
        expr: ExprId,
        value: u128,
    },
    Unary {
        expr: ExprId,
        op: UnaryOp,
        ty: Ty,
    },
    Binary {
        expr: ExprId,
        op: BinaryOp,
        ty: Ty,
        rhs: Ty,
    },
    /// The right operand of `<<` or `>>`, which may be any integer type.
    ShiftAmount {
        expr: ExprId,
        ty: Ty,
    },
    /// A call of a `core` function that rustc's `core` makes
    /// conditionally const, or of a trait's method, in a constant
    /// context: reported once its generic arguments are known, which say
    /// whether the `impl` block is one of `core`'s, `const` in rustc's.
    ConstUnstable {
        function: FunctionId,
        args: &'static [Ty],
        call: TextRange,
        whole: TextRange,
        context: ConstContext,
    },
    /// A path to a constant in a pattern, `N` (not `in_range`) or an end
    /// of `A..=B`.
    ConstPat {
        expr: ExprId,
        in_range: bool,
    },
    Cast {
        expr: ExprId,
        from: Ty,
        to: Ty,
    },
    /// An argument passed through a variadic function's `...`.
    VariadicArg {
        expr: ExprId,
        ty: Ty,
    },
    /// A range pattern, whose type must be an integer type.
    RangePat {
        pat: PatId,
        ty: Ty,
    },
}

struct Ctx<'a> {
    items: &'a ItemTree,
    sigs: &'a Signatures,
    /// What `Self` means in this body.
    self_ty: Option<Ty>,
    /// The generic parameters in scope, by index.
    generics: Vec<Symbol>,
    /// The types of those that are const parameters ([`TypeScope::consts`]).
    const_params: Vec<Option<Ty>>,
    /// [`InferenceResult::const_params`].
    const_param_uses: ArenaMap<Expr, Ty>,
    /// The function's module, where the types in its body are resolved.
    module: flux_hir::ModuleId,
    /// The function whose body this is, whose closures' types name it.
    owner_fn: Option<FunctionId>,
    closure_owner: crate::ClosureOwner,
    /// In a constant, static or `const fn`.
    const_context: Option<ConstContext>,
    // Const rules apply at the operator's expression, including inline consts
    // and runtime closure bodies nested inside a constant.
    const_operators: ArenaMap<Expr, ConstContext>,
    body: &'a Body,
    source_map: &'a BodySourceMap,
    /// Each variable's value and where it was created.
    vars: Vec<(VarValue, TextRange)>,
    /// The old values of the variables that open probes changed, latest
    /// last, for each probe to put back when it ends. Only variables
    /// below `undo_floor` are recorded: the others the innermost probe
    /// created, and removes when it ends.
    undo: Vec<(u32, VarValue)>,
    /// How many variables there were when the innermost probe started.
    undo_floor: Option<usize>,
    stalled: solve::Stalled,
    /// The supertraits of the `impl` the body is in and the associated types
    /// `Self` has through them, once a type written in the body needs them.
    self_namespace: std::cell::OnceCell<SelfNamespace>,
    /// Reusable buffers owned by solver passes.
    obligation_scratch: Vec<Obligation>,
    projection_scratch: Vec<solve::PendingProjection>,
    expr_types: ArenaMap<Expr, Ty>,
    never_coercions: ArenaMap<Expr, Ty>,
    binding_types: ArenaMap<Binding, Ty>,
    field_indices: ArenaMap<Expr, u32>,
    associated_variants: ArenaMap<Expr, (StructId, u32)>,
    resolved_patterns: ArenaMap<Pat, Pat>,
    offsets: ArenaMap<Expr, (Ty, Box<[u32]>)>,
    field_derefs: ArenaMap<Expr, u32>,
    unsized_indices: ArenaMap<Expr, ()>,
    methods: ArenaMap<Expr, Method>,
    reborrows: ArenaMap<Expr, Mutability>,
    deref_coercions: ArenaMap<Expr, u32>,
    overloaded_derefs: ArenaMap<Expr, Vec<OverloadedDeref>>,
    coercion_derefs: ArenaMap<Expr, Vec<OverloadedDeref>>,
    reified: ArenaMap<Expr, Ty>,
    calls: ArenaMap<Expr, (FunctionId, Vec<Ty>)>,
    overloads: ArenaMap<Expr, (FunctionId, Vec<Ty>)>,
    consts: ArenaMap<Expr, (ConstId, Vec<Ty>)>,
    compared_refs: ArenaMap<Expr, ()>,
    try_conversions: ArenaMap<Expr, (FunctionId, Vec<Ty>)>,
    pat_types: ArenaMap<Pat, Ty>,
    let_annotations: ArenaMap<Pat, (TypeRefId, Ty)>,
    /// Exact lexical scope for deferred region walks of written types.
    type_modules: ArenaMap<flux_hir::TypeRef, flux_hir::ModuleId>,
    /// Qualified type roots before normalization, with their original body
    /// inference variables. Region replay must not re-create fresh `_` inputs.
    body_aliases: ArenaMap<flux_hir::TypeRef, crate::AliasTy>,
    pat_derefs: ArenaMap<Pat, u32>,
    pat_refs: ArenaMap<Pat, Mutability>,
    /// Binding modifiers and reference patterns written where a pattern
    /// borrows implicitly, which edition 2024 forbids: reported with the
    /// checks of patterns, after inference, as rustc does.
    mode_errors: Vec<(TextRange, &'static str)>,
    /// Negated literals in patterns, where `-` on an unsigned type is an
    /// unmet `Neg` bound, as rustc reports it.
    negated_pats: FxHashSet<ExprId>,
    /// Paths to constants in patterns, `N` and the ends of `A..=B`.
    const_pats: FxHashSet<ExprId>,
    /// The type the context of an expression wants, where known before
    /// it is inferred: a call or struct expression's generic arguments
    /// follow from it, so mismatches are reported at its parts.
    expected: ArenaMap<Expr, Ty>,
    loops: ArenaMap<Expr, LoopState>,
    /// Variables already reported as needing a type.
    reported_vars: FxHashSet<InferVar>,
    /// `let x;` bindings, which may be assigned once without `mut`.
    uninit_bindings: FxHashSet<BindingId>,
    /// Has errors, or values of erroneous types, once inference is done:
    /// variables left unknown are then not reported.
    tainted: bool,
    unsafe_depth: u32,
    union_write: Option<ExprId>,
    ret: Ty,
    /// The bounds in scope, with the supertraits they imply.
    param_env: Vec<Predicate>,
    /// Which generic parameters have no implicit `Sized` bound.
    unsized_params: Vec<bool>,
    /// What the bounds in scope say associated types are.
    env_projections: std::rc::Rc<[crate::Projection]>,
    /// Equalities from caller proofs only, retaining owner provenance.
    caller_projections: std::rc::Rc<[crate::Projection]>,
    /// In a trait's `impl` block, its trait: `Self::Out` is its type.
    self_trait: Option<crate::TraitRef>,
    /// Associated types whose `Self` is not known yet, each standing for
    /// a variable until it is.
    projections: Vec<solve::PendingProjection>,
    /// Selected impl equalities already registered for fully known arguments.
    registered_impl_projections: FxHashSet<(flux_hir::ImplId, crate::GenericArgs)>,
    /// Selected impl predicates already registered for `(imp, shallow_pred)` so
    /// normalizing deep chains (e.g. nested iterators) does not re-register
    /// nested bounds exponentially.
    registered_impl_predicates: FxHashSet<(flux_hir::ImplId, Predicate)>,
    /// Definite equality checks on closed inputs in this body's caller environment.
    definite_impl_projection_checks: FxHashMap<(flux_hir::ImplId, crate::GenericArgs), bool>,
    /// The associated types being normalized, innermost last: one met
    /// again within its own normalization is rustc's overflow (E0275).
    normalizing: Vec<crate::ty::AliasTy>,
    /// Whether `try_normalize` registers an impl's predicates as obligations.
    /// Disabled only when normalizing an item's own signature at body entry,
    /// whose well-formedness was already checked by `traits::check_well_formed`.
    register_normalize_predicates: bool,
    /// Trait obligations not yet met.
    obligations: Vec<Obligation>,
    deferred_auto_traits: Vec<Obligation>,
    auto_trait_paths: Vec<(Predicate, Option<u32>)>,
    /// Proves closed auto-trait goals ([`Ctx::proves_auto_trait`]).
    auto_trait_proofs: std::cell::OnceCell<flux_solve::traits::RigidSolver<'a>>,
    /// Unmet obligations reported, by range and message.
    reported_unmet: FxHashSet<(TextRange, String)>,
    /// The struct types written in the body, and in a constant, those its
    /// type names, whose bounds are checked once.
    written_wf: FxHashSet<Ty>,
    /// In a constant, the struct types its type names.
    signature_wf: FxHashSet<Ty>,
    deferred: Vec<Deferred>,
    pending_try_returns: Vec<(ExprId, TryResidual, Ty)>,
    try_outputs: Vec<Ty>,
    diverging_match_outputs: Vec<Ty>,
    unsizes: ArenaMap<Expr, Ty>,
    /// The values of the constants array lengths name.
    lens: crate::ArrayLens<'a>,
    /// The closures inferred, whose captures are found once the body is.
    closures: Vec<closure::PendingClosure>,
    /// Calls of closures, whose methods follow from their kinds.
    closure_calls: Vec<closure::ClosureCall>,
    /// The `Fn`-family traits closures whose kinds are not known yet
    /// must implement, by their expressions.
    kind_requirements: Vec<(ExprId, crate::ClosureKind)>,
    /// The signatures closures passed to calls are expected to have.
    closure_hints: ArenaMap<Expr, closure::Hint>,
    /// Closures whose signature or kind was reported as wrong.
    mismatched_closures: FxHashSet<ExprId>,
    /// The closures whose signatures follow from the `Fn`-family bounds
    /// of the parameters they are passed as.
    hinted_closures: FxHashSet<ExprId>,
    /// Coroutines that need to take ownership of the closure environment.
    async_once_only: FxHashSet<ExprId>,
    /// What each closure analyzed captures, innermost first.
    closure_infos: rustc_hash::FxHashMap<ExprId, ClosureInfo>,
    /// The bindings of the closures being inferred, innermost last.
    closure_locals: Vec<FxHashSet<BindingId>>,
    /// Whether the pattern checked is that of a `let` without `else`.
    plain_let: bool,
    /// Whether the expression being inferred has evaluated something that
    /// never finishes (rustc's `FnCtxt::diverges`).
    diverges: bool,
    /// The `match`es of `for` loops, whose arms must be `()`.
    unit_matches: FxHashSet<ExprId>,
    /// Tuple expressions whose elements were coerced to the elements of
    /// the tuple type their context wants, which they have.
    coerced_tuples: FxHashSet<ExprId>,
    /// Closures coerced to function pointers, with their types and the
    /// pointers', which must capture nothing.
    reified_closures: Vec<(ExprId, Ty, Ty)>,
    /// Pointers inferred while joining closure branches with unknown types.
    inferred_closure_pointers: FxHashSet<Ty>,
    /// Generic items whose join needs a signature after type inference.
    inferred_item_pointers: FxHashMap<Ty, Vec<crate::FnDefTy>>,
    /// In a function with opaque types, the variables their hidden types
    /// are, by index, and the generic arguments for which they are its
    /// own (its parameters): where the body names them, as it returns
    /// or calls itself, they are those variables.
    own_opaques: Vec<Ty>,
    own_opaque_args: crate::GenericArgs,
    diagnostics: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
}

impl Ctx<'_> {
    fn expression_edition(&self, expr: ExprId) -> flux_syntax::Edition {
        self.source_map
            .editions
            .get(expr)
            .copied()
            .unwrap_or_else(|| self.items.edition(self.module))
    }

    fn range(&self, expr: ExprId) -> TextRange {
        self.source_map.exprs.get(expr).copied().unwrap_or_default()
    }

    /// Whether the body has errors: reported, or types that are errors
    /// (reported elsewhere, such as a field's type that did not
    /// resolve). rustc reports what needs annotations only without
    /// them, as `tainted_by_errors` says.
    fn tainted(&mut self) -> bool {
        if !self.diagnostics.is_empty() {
            return true;
        }
        let types: Vec<Ty> = self.expr_types.iter().map(|(_, &t)| t).collect();
        types.into_iter().any(|t| self.shallow(t).has_error())
    }

    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            file: flux_hir::FileId::UNKNOWN,
            range,
            message: message.into(),
        });
    }

    /// Reports `message` at `range`, for `expr`, at the level of lint
    /// `name` there.
    fn lint(&mut self, expr: ExprId, name: &'static str, range: TextRange, message: String) {
        self.lens.used_lints.set(true);
        let site = self.source_map.lint_node(expr).or_else(|| {
            let file = match self.closure_owner {
                crate::ClosureOwner::Function(f) => self.items.functions[f].loc.file,
                crate::ClosureOwner::Const(c) => self.items.consts[c].loc.file,
            };
            self.items.lint_node_at(file, self.range(expr))
        });
        let level = site.map_or(flux_hir::LintLevel::Deny, |(file, node)| {
            self.items.lint_level(self.module, file, node, name)
        });
        match level {
            flux_hir::LintLevel::Allow => {}
            flux_hir::LintLevel::Expect => {
                if let Some((file, node)) = site {
                    self.items
                        .fulfill_lint_expectation(self.module, file, node, name);
                }
            }
            flux_hir::LintLevel::Warn => self.warnings.push(Diagnostic::new(range, message)),
            flux_hir::LintLevel::Deny | flux_hir::LintLevel::Forbid => self.error(range, message),
        }
    }

    /// The generic arguments of a use of an item, a `kind` with `count`
    /// parameters of its own: those `written`, or new variables created
    /// at `origin`.
    #[allow(
        clippy::too_many_arguments,
        reason = "const parameter types use declaration scope while arguments use caller scope"
    )]
    fn own_args(
        &mut self,
        kind: &str,
        declaration_module: flux_hir::ModuleId,
        params: &[flux_hir::GenericParam],
        default_owner: Option<flux_hir::def_map::Def>,
        written: Option<&SegmentArgs>,
        argument: bool,
        origin: TextRange,
    ) -> Vec<Ty> {
        let count = params.len();
        // `f::<>` is `f`.
        let Some(written) = written.filter(|w| !w.types.is_empty()) else {
            return (0..count).map(|_| self.new_var(false, origin)).collect();
        };
        let message = if default_owner.is_some() {
            crate::type_arg_count(kind, params, written.types.len())
        } else {
            (written.types.len() != count)
                .then(|| wrong_arg_count(kind, count, written.types.len()))
        };
        if let Some(message) = message {
            self.error(written.segment, message);
            return vec![Ty::ERROR; count];
        }
        let mut args: Vec<Ty> = written
            .types
            .iter()
            .zip(params)
            .map(|(&ty, param)| {
                self.resolve_generic_arg_ref_in(ty, param, declaration_module, argument)
            })
            .collect();
        if let Some(owner) = default_owner {
            let scope = TypeScope {
                defaults: Some(&self.sigs.trait_defaults),
                struct_fields: Some(&self.sigs.structs),
                lens: Some(&self.lens),
                unsized_params: &self.unsized_params,
                bounds: &self.param_env,
                size_sigs: Some(self.sigs),
                ..TypeScope::default()
            };
            let mut errors = Vec::new();
            crate::fill_type_defaults(self.items, owner, &mut args, scope, &mut errors);
            for (range, message) in errors {
                self.error(range, message);
            }
        }
        args
    }

    /// The generic argument `ty_ref` of the body, for `param`: a type, or
    /// for a const parameter, a constant.
    fn resolve_generic_arg_ref(
        &mut self,
        ty_ref: TypeRefId,
        param: &flux_hir::GenericParam,
        declaration_module: flux_hir::ModuleId,
    ) -> Ty {
        self.resolve_generic_arg_ref_in(ty_ref, param, declaration_module, true)
    }

    fn resolve_generic_arg_ref_in(
        &mut self,
        ty_ref: TypeRefId,
        param: &flux_hir::GenericParam,
        declaration_module: flux_hir::ModuleId,
        argument: bool,
    ) -> Ty {
        if !param.is_const() {
            return self.resolve_body_type(ty_ref, false, argument);
        }
        let range = self
            .source_map
            .types
            .get(ty_ref)
            .copied()
            .unwrap_or_default();
        let mut errors = Vec::new();
        let ty = crate::resolve_generic_arg(
            self.items,
            self.module,
            declaration_module,
            Some(param),
            &self.body.types[ty_ref],
            self.body_type_scope(),
            range,
            &mut errors,
        );
        for (at, message) in errors {
            self.error(at, message);
        }
        self.fill_placeholders(ty, range)
    }

    /// The struct or enum of `constructor`, a variant, as used by
    /// expression `at`, whose generic arguments are those written there,
    /// `Self`'s, or new variables.
    fn instantiate_struct(
        &mut self,
        constructor: (StructId, u32),
        at: Option<ExprId>,
        origin: TextRange,
    ) -> Ty {
        let generics = at.and_then(|e| self.body.generic_args.get(e));
        self.instantiate_adt(constructor, generics, true, origin)
    }

    /// The struct or enum of variant `constructor` with the generic
    /// arguments of a path, after the struct, or after the enum or its
    /// variant (`E::<T>::A`, `E::A::<T>`), not both.
    /// In an expression (`expr`), written lifetimes are left to
    /// [`InferenceResult::expr_regions`]; in a pattern they are not
    /// supported.
    fn instantiate_adt(
        &mut self,
        constructor: (StructId, u32),
        generics: Option<&flux_hir::PathGenerics>,
        expr: bool,
        origin: TextRange,
    ) -> Ty {
        let (strukt, variant) = constructor;
        let def = &self.items.structs[strukt];
        let written = |args: &&SegmentArgs| !args.types.is_empty() || !args.lifetimes.is_empty();
        let enum_args = generics.and_then(|g| g.ty.as_ref()).filter(written);
        if let Some(generics) = generics
            && def.is_enum()
            && let Some(args) = generics.item.as_ref().filter(written)
        {
            let renamed =
                generics.self_type || generics.qualified_constructor.or(generics.alias).is_some();
            if renamed || enum_args.is_some() {
                let what = match def.variant(variant) {
                    _ if renamed => "this type".to_owned(),
                    v if v.kind == StructKind::Tuple => format!("tuple variant `{}`", v.name),
                    v if v.kind == StructKind::Unit => format!("unit variant `{}`", v.name),
                    v => format!("variant `{}`", v.name),
                };
                let first = args
                    .types
                    .first()
                    .and_then(|&t| self.source_map.types.get(t));
                let range = first.copied().unwrap_or(args.range);
                let kind = if args.types.is_empty() {
                    "lifetime"
                } else {
                    "type"
                };
                self.error(range, format!("{kind} arguments are not allowed on {what}"));
            }
        }
        if generics.is_some_and(|g| g.self_type)
            && let Some(self_ty) = self.self_ty
        {
            return self.normalize(self_ty, origin);
        }
        if let Some(generics) = generics
            && let Some(written) = generics.qualified_constructor.or(generics.alias)
        {
            // An explicit qualifier follows type syntax, including defaults
            // and required arguments. Ordinary alias paths can infer arguments.
            let ty = if generics.qualified_constructor.is_some() {
                self.resolve_body_type(written, false, expr)
            } else {
                self.resolve_path_type(written, expr, true)
            };
            return match ty.kind() {
                TyKind::Adt(adt, _) if adt.strukt == strukt => ty,
                _ => Ty::ERROR,
            };
        }
        let written = enum_args
            .or_else(|| generics.and_then(|g| g.item.as_ref().or(g.ty.as_ref())))
            .cloned();
        if def.generics.is_empty() && written.is_none() {
            return Ty::adt(strukt, def.name, &[]);
        }
        let kind = if def.is_enum() { "enum" } else { "struct" };
        let args = self.own_args(
            kind,
            def.loc.module,
            &def.generics.params,
            Some(flux_hir::def_map::Def::Struct(strukt)),
            written.as_ref(),
            expr,
            origin,
        );
        Ty::adt(strukt, def.name, &args)
    }

    /// The types of the fields of variant `variant` of `ty`, normalized.
    fn variant_fields_of(&mut self, ty: Ty, variant: u32, range: TextRange) -> &'static [Ty] {
        let fields = flux_solve::substituted_variant_fields(self.sigs, ty, variant).unwrap_or(&[]);
        if !fields.iter().any(|f| f.has_aliases()) {
            return fields;
        }
        crate::ty::map_list(fields, |f| self.normalize(f, range))
    }

    /// The values of a variant's fields as the values of all the fields
    /// of its enum, for [`Self::register_struct_bounds`].
    fn variant_values(
        &self,
        strukt: StructId,
        variant: u32,
        values: Vec<Option<ExprId>>,
    ) -> Vec<Option<ExprId>> {
        let Some(starts) = self.sigs.variant_starts.get(strukt) else {
            return values;
        };
        let mut all = vec![None; *starts.last().unwrap_or(&0) as usize];
        // Values past the variant's fields are errors reported elsewhere.
        let fields = starts[variant as usize] as usize..starts[variant as usize + 1] as usize;
        for (slot, value) in all[fields].iter_mut().zip(values) {
            *slot = value;
        }
        all
    }

    /// The type whose block an associated function must be in, as the
    /// path `expr` naming it says: `S<A>` in `S::<A>::f`, `Self` in
    /// `Self::f`, or nothing.
    fn path_target(&mut self, expr: ExprId, function: FunctionId) -> Option<Ty> {
        let owner = self.items.impl_of(function)?;
        self.impl_path_target(expr, owner)
    }

    /// [`Self::path_target`] for an item of `impl` block `owner`.
    fn impl_path_target(&mut self, expr: ExprId, owner: flux_hir::ImplId) -> Option<Ty> {
        let generics = self.body.generic_args.get(expr)?;
        if generics.self_type {
            return self.self_ty;
        }
        let written = generics.ty.clone()?;
        let TyKind::Adt(adt, _) = self.sigs.impls.get(owner)?.kind() else {
            return None;
        };
        let params = &self.items.structs[adt.strukt].generics.params;
        let args = self.own_args(
            "struct",
            self.items.structs[adt.strukt].loc.module,
            params,
            Some(flux_hir::def_map::Def::Struct(adt.strukt)),
            Some(&written),
            true,
            self.range(expr),
        );
        let ty = Ty::adt(adt.strukt, adt.name, &args);
        // `W::<u8>`, which must meet `W`'s bounds.
        let range = TextRange::new(self.range(expr).start(), written.range.end());
        self.register_wf(ty, range, true);
        Some(ty)
    }

    /// "expected function, found `i32`", for a call of `callee`, of type
    /// `ty`.
    fn not_callable(&mut self, callee: ExprId, ty: Ty) {
        if ty == Ty::ERROR {
            return;
        }
        let ty = self.describe(ty);
        self.error(
            self.range(callee),
            format!("expected function, found `{ty}`"),
        );
    }

    /// The type of a path to constant `konst`, resolved by name: one of
    /// a generic `impl` block is for the type the path says, or one to
    /// infer.
    fn path_const(&mut self, expr: ExprId, konst: ConstId) -> Ty {
        let items = self.items;
        let Some(owner) = items.consts[konst].owner.and_then(flux_hir::Owner::as_impl) else {
            let ty = self.sigs.consts.get(konst).copied().unwrap_or(Ty::ERROR);
            return self.normalize(ty, self.range(expr));
        };
        if items.impls[owner].generics.is_empty() {
            let ty = self.sigs.consts.get(konst).copied().unwrap_or(Ty::ERROR);
            return self.normalize(ty, self.range(expr));
        }
        let target = self.impl_path_target(expr, owner);
        // Of blocks for different instances of a struct with a constant
        // of one name, the one for the type the path says.
        let name = items.consts[konst].name;
        let konst = match (items.impls[owner].target, name) {
            (Some(target_struct), Some(name)) => {
                let candidates = items.assoc.get(&(target_struct, name));
                let candidates: Vec<ConstId> = candidates
                    .map_or(&[][..], |v| v)
                    .iter()
                    .filter_map(|&item| match item {
                        AssocItem::Const(c) => Some(c),
                        AssocItem::Function(_) => None,
                    })
                    .collect();
                let mut found = candidates.iter().copied().filter(|&c| {
                    let imp = items.consts[c].owner.and_then(flux_hir::Owner::as_impl);
                    match (target, imp) {
                        (Some(target), Some(imp)) => self.impl_applies(imp, target),
                        _ => true,
                    }
                });
                match (found.next(), found.next()) {
                    (Some(c), None) => c,
                    (None, _) => {
                        let message = self.not_found(target, name);
                        let segment = self.source_map.segments.get(expr).copied();
                        self.error(segment.unwrap_or_else(|| self.range(expr)), message);
                        return Ty::ERROR;
                    }
                    (Some(_), Some(_)) => {
                        let segment = self.source_map.segments.get(expr).copied();
                        self.error(
                            segment.unwrap_or_else(|| self.range(expr)),
                            "multiple applicable items in scope",
                        );
                        return Ty::ERROR;
                    }
                }
            }
            _ => konst,
        };
        self.instantiate_const(expr, konst, target, None)
    }

    /// The type of associated constant `konst` as path `expr` names it,
    /// for type `target` if known (`Self`, for a trait's) and the trait's
    /// arguments if given, whose generic arguments it records.
    fn instantiate_const(
        &mut self,
        expr: ExprId,
        konst: ConstId,
        target: Option<Ty>,
        trait_args: Option<&[Ty]>,
    ) -> Ty {
        let (items, sigs) = (self.items, self.sigs);
        let data = &items.consts[konst];
        let range = self.range(expr);
        // A constant has no generic parameters of its own.
        let written = self
            .body
            .generic_args
            .get(expr)
            .and_then(|g| g.item.as_ref());
        if let Some(written) = written.filter(|w| !w.types.is_empty()) {
            let got = written.types.len();
            let (s, verb) = if got == 1 { ("", "was") } else { ("s", "were") };
            self.error(
                written.segment,
                format!(
                    "associated constant takes 0 generic arguments but {got} generic argument{s} {verb} supplied"
                ),
            );
        }
        let mut args = Vec::new();
        match data.owner {
            Some(flux_hir::Owner::Trait(t)) => {
                args.push(target.unwrap_or_else(|| self.new_var(false, range)));
                match trait_args {
                    Some(given) => args.extend_from_slice(given),
                    None => {
                        let count = items.traits[t].generics.len();
                        args.extend((0..count).map(|_| self.new_var(false, range)));
                    }
                }
            }
            Some(flux_hir::Owner::Impl(imp)) => {
                let count = items.impls[imp].generics.len();
                let vars: Vec<Ty> = (0..count).map(|_| self.new_var(false, range)).collect();
                let impl_ty = sigs
                    .impls
                    .get(imp)
                    .copied()
                    .unwrap_or(Ty::ERROR)
                    .subst(&vars);
                if let Some(target) = target {
                    self.unify_impl_type(impl_ty, target, 0);
                }
                args.extend(vars);
            }
            None => {}
        }
        self.register_const_bounds(expr, konst, &args, target);
        self.consts.insert(expr, (konst, args.clone()));
        let ty = sigs
            .consts
            .get(konst)
            .copied()
            .unwrap_or(Ty::ERROR)
            .subst(&args);
        self.normalize(ty, range)
    }

    /// A default can constrain the selected impl's regions, even if the
    /// erased types match. Omitted arguments need a row before they can do so.
    fn check_trait_default_regions(
        &mut self,
        expr: ExprId,
        owner: Option<flux_hir::Owner>,
        args: &[Ty],
    ) {
        let Some(flux_hir::Owner::Trait(trait_)) = owner else {
            return;
        };
        let Expr::Path(Res::Assoc {
            trait_: Some(written_trait),
            ..
        }) = self.body.exprs[expr]
        else {
            return;
        };
        if written_trait != trait_ {
            return;
        }
        let Some(written) = self.body.generic_args.get(expr).and_then(|g| g.ty.as_ref()) else {
            return;
        };
        let end = 1 + self.items.traits[trait_].generics.params.len();
        let start = 1 + written.types.len();
        if args.get(start..end).is_some_and(|defaults| {
            defaults
                .iter()
                .any(|&ty| crate::regions::slots(self.items, ty) != 0)
        }) {
            self.error(
                written.segment,
                "lifetimes in default trait type arguments are not supported yet",
            );
        }
    }

    /// Whether the lexical function enables every callee feature. Closures
    /// share owner_fn; nested function items get their own body owner.
    fn has_function_features(&self, function: FunctionId) -> bool {
        let needed = self.items.functions[function]
            .target_features
            .as_deref()
            .unwrap_or(&[]);
        let enabled = self
            .owner_fn
            .and_then(|f| self.items.functions[f].target_features.as_deref())
            .unwrap_or(&[]);
        needed.iter().all(|feature| {
            (enabled.iter())
                .any(|own| flux_hir::enables_target_feature(own.as_str(), feature.as_str()))
        })
    }

    fn function_needs_unsafe(&self, function: FunctionId, callee: ExprId) -> bool {
        let data = &self.items.functions[function];
        // These std functions became unsafe at direct call sites in 2024.
        // Their function item and pointer types are unsafe in every edition.
        let legacy_env_call = data.is_unsafe
            && matches!(data.name.as_str(), "set_var" | "remove_var")
            && self.expression_edition(callee) != flux_syntax::Edition::E2024
            && self.items.is_std(data.loc.module)
            && self.items.module_path(data.loc.module) == "std::env";
        (data.is_unsafe && !legacy_env_call) || !self.has_function_features(function)
    }

    /// An inline constant's reification owner has no target features, even
    /// when its enclosing runtime function permits direct feature calls.
    fn can_reify_function_features(&self, function: FunctionId) -> bool {
        if matches!(
            self.const_context,
            Some(ConstContext::Const | ConstContext::Static)
        ) {
            self.items.functions[function]
                .target_features
                .as_deref()
                .unwrap_or(&[])
                .is_empty()
        } else {
            self.has_function_features(function)
        }
    }

    /// The one of `candidates`, associated functions with one name, whose
    /// block may be for `target`: `Err` with how many are if not one.
    pub(super) fn select(
        &mut self,
        candidates: impl Iterator<Item = FunctionId>,
        target: Option<Ty>,
    ) -> Result<FunctionId, usize> {
        let items = self.items;
        let mut first = None;
        let mut competing = Vec::new();
        for f in candidates {
            if items.is_std(items.functions[f].loc.module)
                && items
                    .impl_of(f)
                    .is_some_and(|id| items.impls[id].trait_.is_none())
                && !items.std_available(self.module)
            {
                continue;
            }
            let applies = match (target, items.impl_of(f)) {
                (Some(target), Some(owner)) => self.impl_applies(owner, target),
                _ => true,
            };
            if applies {
                if first.is_none() {
                    first = Some(f);
                } else {
                    competing.push(f);
                }
            }
        }
        if competing.is_empty() {
            return first.ok_or(0);
        }
        let mut possible = first.into_iter().chain(competing).filter(|&f| {
            target.is_none_or(|ty| {
                items
                    .impl_of(f)
                    .is_none_or(|owner| items.impls[owner].trait_.is_some())
                    || self.inherent_bounds_possible(f, ty)
            })
        });
        let first = possible.next().ok_or(0usize)?;
        let remaining = possible.count();
        if remaining == 0 {
            Ok(first)
        } else {
            Err(1 + remaining)
        }
    }

    /// Whether an `impl` block for `pattern`, in terms of its parameters,
    /// may be for `ty`: whether they unify, with variables standing for
    /// any type and each parameter for the type it first matched.
    fn impl_applies(&mut self, owner: flux_hir::ImplId, ty: Ty) -> bool {
        let pattern = self.sigs.impls.get(owner).copied().unwrap_or(Ty::ERROR);
        // Most candidates are for another type altogether.
        if let (TyKind::Adt(a, _), TyKind::Adt(b, _)) = (pattern.kind(), self.shallow(ty).kind())
            && a != b
        {
            return false;
        }
        self.probe(|cx| {
            let args: Vec<_> = (0..cx.items.impls[owner].generics.len())
                .map(|_| cx.new_var(false, TextRange::default()))
                .collect();
            cx.unify_impl_type(pattern.subst(&args), ty, 0)
        })
    }

    /// The generic arguments of a call of `function` at `expr`, a path
    /// or a method call, on a value of, or through a path naming,
    /// `target`, if known: the `impl` block's, which must be for
    /// `target`, then its own.
    fn instantiate_fn(
        &mut self,
        expr: ExprId,
        function: FunctionId,
        target: Option<Ty>,
        trait_args: Option<&[Ty]>,
        origin: TextRange,
    ) -> Vec<Ty> {
        let (items, sigs) = (self.items, self.sigs);
        let data = &items.functions[function];
        let mut args = Vec::new();
        if let Some(flux_hir::Owner::Trait(t)) = data.owner {
            // `Self`, then the trait's parameters.
            args.push(target.unwrap_or_else(|| self.new_var(false, origin)));
            match trait_args {
                Some(given) => args.extend_from_slice(given),
                None => {
                    let count = items.traits[t].generics.len();
                    args.extend((0..count).map(|_| self.new_var(false, origin)));
                }
            }
        }
        if let Some(owner) = items.impl_of(function) {
            let count = items.impls[owner].generics.len();
            let vars: Vec<Ty> = (0..count).map(|_| self.new_var(false, origin)).collect();
            let impl_ty = sigs
                .impls
                .get(owner)
                .copied()
                .unwrap_or(Ty::ERROR)
                .subst(&vars);
            if let Some(target) = target {
                // Selection checked that the block is for `target`.
                let unified = self.unify_impl_type(impl_ty, target, 0);
                debug_assert!(unified, "selected impl block is not for `{target:?}`");
            }
            args.extend(vars);
        }
        let kind = function_kind(data);
        let written = self
            .body
            .generic_args
            .get(expr)
            .and_then(|g| g.item.clone());
        // Those made for `impl Trait` parameters cannot be written.
        let explicit = data.generics.explicit_len();
        let own = self.own_args(
            kind,
            data.loc.module,
            &data.generics.params[..explicit],
            None,
            written.as_ref(),
            true,
            origin,
        );
        args.extend(own);
        for _ in explicit..data.generics.len() {
            args.push(self.new_var(false, origin));
        }
        self.calls.insert(expr, (function, args.clone()));
        args
    }

    // Expressions.

    fn infer_expr(&mut self, id: ExprId) -> Ty {
        if let Some(context) = self.const_context
            && matches!(
                self.body.exprs[id],
                Expr::Unary { .. } | Expr::Binary { .. } | Expr::Index { .. }
            )
        {
            self.const_operators.insert(id, context);
        }
        let outer = std::mem::replace(&mut self.diverges, false);
        let ty = self.infer_expr_inner(id);
        self.diverges |= outer || self.shallow(ty) == Ty::NEVER;
        self.expr_types.insert(id, ty);
        ty
    }

    fn infer_expr_inner(&mut self, id: ExprId) -> Ty {
        let body = self.body;
        match &body.exprs[id] {
            Expr::Pin(expr) => {
                let ty = self.infer_expr(*expr);
                let pointer = Ty::new(TyKind::Ref(Mutability::Mut, ty));
                let Some(&pin) = self.items.lang_enums.get(&Symbol::intern("pin")) else {
                    return Ty::ERROR;
                };
                Ty::adt(pin, self.items.structs[pin].name, &[pointer])
            }
            Expr::OffsetOf { container, fields } => {
                let root = self.resolve_body_type(*container, false, false);
                let mut ty = root;
                let mut indices = Vec::new();
                for &name in fields {
                    ty = self.normalize(ty, self.range(id));
                    let found = match ty.kind() {
                        TyKind::Adt(adt, args) if !self.items.structs[adt.strukt].is_enum() => {
                            let def = &self.items.structs[adt.strukt];
                            def.field(name).map(|(i, _)| {
                                if !self.items.is_visible(def.fields[i].vis, self.module) {
                                    self.error(
                                        self.range(id),
                                        format!("field `{name}` is private"),
                                    );
                                }
                                (i, self.sigs.structs[adt.strukt][i].subst(args))
                            })
                        }
                        TyKind::Tuple(elements) => {
                            tuple_index(name).and_then(|i| Some((i, *elements.get(i)?)))
                        }
                        _ => None,
                    };
                    let Some((index, field_ty)) = found else {
                        self.error(self.range(id), format!("no field `{name}` on type `{ty}`"));
                        return Ty::ERROR;
                    };
                    indices.push(index as u32);
                    ty = field_ty;
                }
                if self.is_unsized(root) {
                    self.error(
                        self.range(id),
                        "offsets in unsized types are not supported yet",
                    );
                    return Ty::ERROR;
                }
                self.offsets.insert(id, (root, indices.into_boxed_slice()));
                Ty::int(IntTy::Usize)
            }
            Expr::InlineAsm(asm) => {
                if !asm.options.naked && self.unsafe_depth == 0 {
                    self.error(
                        self.range(id),
                        "use of inline assembly is unsafe and requires unsafe block",
                    );
                }
                if self.const_context.is_some() {
                    self.error(
                        self.range(id),
                        "inline assembly is not allowed in constants",
                    );
                }
                for (&operand, register) in
                    body.lists[asm.operands].iter().zip(asm.registers.iter())
                {
                    if *register == flux_hir::AsmRegister::Sym
                        && matches!(body.exprs[operand], Expr::Path(Res::Static(_)))
                    {
                        // Naming a symbol does not read its static storage.
                        self.unsafe_depth += 1;
                        self.infer_expr(operand);
                        self.unsafe_depth -= 1;
                    } else {
                        self.infer_expr(operand);
                    }
                    if !register.input_only() {
                        let output = asm
                            .outputs
                            .iter()
                            .find(|(index, _)| body.lists[asm.operands][*index as usize] == operand)
                            .map(|(_, expr)| *expr);
                        if let Some(Some(output)) = output {
                            self.infer_expr(output);
                        }
                        if output != Some(None) {
                            self.check_place(
                                id,
                                output.flatten().unwrap_or(operand),
                                output.is_some() || register.output_only(),
                            );
                        }
                    }
                }
                self.deferred.push(Deferred::InlineAsm { expr: id });
                if asm.options.noreturn {
                    Ty::NEVER
                } else {
                    Ty::UNIT
                }
            }
            Expr::Missing => Ty::ERROR,
            Expr::Literal(Literal::Float { suffix, text }) => {
                self.deferred.push(Deferred::FloatLiteral {
                    expr: id,
                    text: *text,
                });
                match suffix.and_then(FloatTy::from_name) {
                    Some(float) => Ty::float(float),
                    None => self.new_float_var(self.range(id)),
                }
            }
            Expr::Literal(Literal::Bool(_)) => Ty::BOOL,
            Expr::Literal(Literal::CStr(_)) => c_str_ref(),
            Expr::Literal(Literal::Char(_)) => Ty::CHAR,
            Expr::Literal(Literal::Str(_)) => Ty::new(TyKind::Ref(Mutability::Not, Ty::STR)),
            Expr::Literal(Literal::ByteStr(bytes)) => Ty::new(TyKind::Ref(
                Mutability::Not,
                Ty::array(Ty::int(IntTy::U8), bytes.len() as u64),
            )),
            Expr::Literal(Literal::Int { value, suffix }) => {
                self.deferred.push(Deferred::IntLiteral {
                    expr: id,
                    value: *value,
                });
                match suffix.and_then(IntTy::from_name) {
                    Some(int) => Ty::int(int),
                    None => self.new_var(true, self.range(id)),
                }
            }
            Expr::Path(Res::Local(binding)) => self
                .binding_types
                .get(*binding)
                .copied()
                .unwrap_or(Ty::ERROR),
            Expr::Path(Res::Assoc { ty, trait_, name }) => {
                let receiver = ty.map(|written| self.resolve_assoc_self(id, written));
                if trait_.is_none()
                    && let Some(receiver) = receiver
                    && let Some((strukt, variant, target)) =
                        self.resolve_assoc_variant(id, receiver, *name)
                {
                    if self.items.structs[strukt].variant(variant).kind == StructKind::Unit {
                        self.associated_variants.insert(id, (strukt, variant));
                        self.meet_expectation(id, target, &[]);
                        return target;
                    }
                    if !self.const_pats.contains(&id)
                        && let Some(&ctor) = self.items.ctor_fns.get(&(strukt, variant))
                    {
                        if crate::regions::slots(self.items, target) != 0 {
                            self.error(
                                self.range(id),
                                "lifetimes in projected tuple variant constructors are not supported yet",
                            );
                            return Ty::ERROR;
                        }
                        return self.fn_item(id, ctor, Some(target), None);
                    }
                }
                match self.resolve_assoc(id, receiver, *trait_, *name) {
                    Some((AssocItem::Const(c), target, trait_args)) => {
                        self.instantiate_const(id, c, target, trait_args.as_deref())
                    }
                    Some((AssocItem::Function(_), target, _)) if self.const_pats.contains(&id) => {
                        let path = match (target, trait_) {
                            (Some(target), Some(t)) if ty.is_some() => {
                                format!("<{target} as {}>::{name}", self.items.traits[*t].name)
                            }
                            (Some(target), _) => format!("{target}::{name}"),
                            (None, _) => name.to_string(),
                        };
                        self.error(
                            self.range(id),
                            format!(
                                "expected unit struct, unit variant or constant, found associated function `{path}`"
                            ),
                        );
                        Ty::ERROR
                    }
                    Some((AssocItem::Function(f), target, trait_args)) => {
                        self.fn_item(id, f, target, trait_args)
                    }
                    None => Ty::ERROR,
                }
            }
            Expr::Path(Res::Function(f)) => match self.select_path_fn(id, *f) {
                Some((f, target, trait_args)) => self.fn_item(id, f, target, trait_args),
                None => Ty::ERROR,
            },
            Expr::Path(Res::Struct(strukt))
                if self.items.externally_non_exhaustive(*strukt, self.module) =>
            {
                self.error(
                    self.range(id),
                    "cannot use non-exhaustive struct constructor outside its defining crate",
                );
                Ty::ERROR
            }
            Expr::Path(Res::Struct(strukt)) => match self.items.structs[*strukt].kind {
                StructKind::Unit => self.instantiate_struct((*strukt, 0), Some(id), self.range(id)),
                // Its constructor, a function (`.map(Wrapper)`).
                _ => match self.items.ctor_fns.get(&(*strukt, 0)) {
                    Some(&f) => self.fn_item(id, f, None, None),
                    None => {
                        self.error(
                            self.range(id),
                            "tuple struct constructors as values are not supported yet",
                        );
                        Ty::ERROR
                    }
                },
            },
            Expr::Path(Res::Variant(strukt, variant)) => {
                match self.items.structs[*strukt].variant(*variant).kind {
                    StructKind::Unit => {
                        let ty =
                            self.instantiate_struct((*strukt, *variant), Some(id), self.range(id));
                        self.meet_expectation(id, ty, &[]);
                        ty
                    }
                    _ => match self.items.ctor_fns.get(&(*strukt, *variant)) {
                        Some(&f) => self.fn_item(id, f, None, None),
                        None => {
                            self.error(
                                self.range(id),
                                "tuple variant constructors as values are not supported yet",
                            );
                            Ty::ERROR
                        }
                    },
                }
            }
            Expr::Path(Res::Const(c)) => self.path_const(id, *c),
            // A const parameter's value has its type.
            Expr::Path(Res::ConstParam(name)) => {
                let Some(index) = self.generics.iter().rposition(|n| n == name) else {
                    return Ty::ERROR;
                };
                self.const_param_uses
                    .insert(id, Ty::param(index as u32, *name));
                self.const_params
                    .get(index)
                    .copied()
                    .flatten()
                    .unwrap_or(Ty::ERROR)
            }
            Expr::Path(Res::Static(c)) => {
                if (self.items.consts[*c].is_static_mut()
                    || self.items.consts[*c].extern_symbol.is_some())
                    && self.unsafe_depth == 0
                {
                    self.error(
                        self.range(id),
                        if self.items.consts[*c].extern_symbol.is_some() {
                            "use of extern static is unsafe and requires unsafe function or block"
                        } else {
                            "use of mutable static is unsafe and requires unsafe function or block"
                        },
                    );
                }
                let ty = self.sigs.consts.get(*c).copied().unwrap_or(Ty::ERROR);
                self.normalize(ty, self.range(id))
            }
            Expr::Path(Res::Err) => Ty::ERROR,
            Expr::Tuple(fields) => {
                // Where the context wants a tuple, each element is a
                // coercion site for its element, as in rustc's
                // `check_expr_tuple`.
                let expected = self.expected.get(id).copied();
                if let Some(expected) = expected
                    && let TyKind::Tuple(elements) = self.shallow(expected).kind()
                    && elements.len() == fields.len()
                {
                    for (&field, &element) in self.body.lists[*fields].iter().zip(elements) {
                        self.expect(field, element);
                        let ty = self.infer_expr(field);
                        self.coerce(ty, element, field);
                    }
                    self.coerced_tuples.insert(id);
                    return Ty::tuple(elements);
                }
                let elements: Vec<Ty> = self.body.lists[*fields]
                    .iter()
                    .map(|&f| self.infer_expr(f))
                    .collect();
                Ty::tuple(&elements)
            }
            Expr::Field { expr, name } => self.infer_field(id, *expr, *name),
            Expr::Array(elements) => {
                let elem = match self.expected_elem(id) {
                    Some(elem) => elem,
                    None => {
                        // Function items of different functions coerce to
                        // their pointer type, as in rustc.
                        let mut types: Vec<(ExprId, Ty)> = Vec::new();
                        for &element in self.body.lists[*elements].iter() {
                            // Earlier elements supply coercion context to later
                            // constructors, including tuple fields like Some(&T).
                            if let Some(&(_, first)) = types.first() {
                                self.expect(element, first);
                            }
                            types.push((element, self.infer_expr(element)));
                        }
                        if let Some(ptr) = self.fn_lub(&types) {
                            return Ty::array(ptr, elements.len() as u64);
                        }
                        let elem = self
                            .array_reference_target(&types)
                            .unwrap_or_else(|| self.new_var(false, self.range(id)));
                        for (element, ty) in types {
                            self.coerce(ty, elem, element);
                        }
                        return Ty::array(elem, elements.len() as u64);
                    }
                };
                for &element in self.body.lists[*elements].iter() {
                    self.expect(element, elem);
                    let ty = self.infer_expr(element);
                    self.coerce(ty, elem, element);
                }
                Ty::array(elem, elements.len() as u64)
            }
            Expr::Repeat { value, count } => {
                let elem = self.expected_elem(id);
                if let Some(elem) = elem {
                    self.expect(*value, elem);
                }
                let ty = self.infer_expr(*value);
                let elem = match elem {
                    Some(elem) => {
                        self.coerce(ty, elem, *value);
                        elem
                    }
                    None => ty,
                };
                let len = if let Some(count) = count {
                    let mut errors = Vec::new();
                    let scope = TypeScope {
                        self_ty: self.self_ty,
                        generics: &self.generics,
                        consts: &self.const_params,
                        lens: Some(&self.lens),
                        ..TypeScope::default()
                    };
                    let len = crate::array_len(self.items, self.module, count, scope, &mut errors);
                    for (range, message) in errors {
                        self.error(range, message);
                    }
                    let Some(len) = len else {
                        return Ty::ERROR;
                    };
                    len
                } else {
                    self.new_var(false, self.range(id))
                };
                let constant = body.repeat_const_operand(*value);
                if count.is_none() && !constant {
                    // Lengths of zero and one do not require a Copy operand.
                    self.deferred.push(Deferred::RepeatCopy {
                        value: *value,
                        elem,
                        len,
                    });
                } else if len.as_usize().is_none_or(|n| n > 1)
                    && !constant
                    && let Some(&copy) = self.items.lang_traits.get(&flux_intern::sym::copy)
                {
                    let trait_ref = crate::TraitRef {
                        trait_: copy,
                        name: self.items.traits[copy].name,
                        args: Ty::list(&[]),
                    };
                    let range = self.range(*value);
                    self.register(
                        trait_ref.with_self(elem),
                        range,
                        solve::ObligationKind::Bound,
                    );
                }
                Ty::array_of(elem, len)
            }
            Expr::Index { base, index } => self.infer_index(id, *base, *index),
            Expr::Record {
                target,
                fields,
                spread,
            } => self.infer_record(id, *target, &self.body.lists[*fields], *spread),
            Expr::Let { pat, expr } => {
                let ty = self.infer_expr(*expr);
                self.check_pat(*pat, ty, false);
                self.mutable_pattern_place(*pat, *expr);
                Ty::BOOL
            }
            Expr::Match { scrutinee, arms } => {
                self.infer_match(id, *scrutinee, &self.body.lists[*arms])
            }
            Expr::Block {
                stmts,
                tail,
                is_unsafe,
            } => {
                // A block with items resolves names in its own module.
                let outer = self.module;
                let mut hidden = Vec::new();
                if let Some(&module) = body.block_modules.get(id) {
                    self.module = module;
                    hidden = self.hide_generics(module);
                }
                let outer_unsafe = self.unsafe_depth;
                // An inline constant is checked in constant context while
                // inheriting an enclosing `unsafe` block, matching rustc.
                let const_block = body.const_blocks.get(id).is_some();
                let outer_context = self.const_context;
                if const_block {
                    self.const_context = Some(ConstContext::Const);
                }
                self.unsafe_depth += u32::from(*is_unsafe);
                let ty = self.infer_block(&self.body.lists[*stmts], *tail);
                self.const_context = outer_context;
                self.unsafe_depth = outer_unsafe;
                self.module = outer;
                for (index, name) in hidden {
                    self.generics[index] = name;
                }
                ty
            }
            Expr::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = self.infer_expr(*condition);
                self.coerce(cond, Ty::BOOL, *condition);
                // Both branches are coercion sites for the type the
                // context wants, if it is known (rustc's `CoerceMany`).
                let expected = self.coercion_target(id).filter(|_| else_branch.is_some());
                if let Some(expected) = expected {
                    self.expect(*then_branch, expected);
                }
                let cond_diverges = std::mem::replace(&mut self.diverges, false);
                let then_ty = self.infer_expr(*then_branch);
                let then_diverges = std::mem::replace(&mut self.diverges, false);
                match else_branch {
                    None => {
                        self.diverges = cond_diverges;
                        self.coerce(then_ty, Ty::UNIT, *then_branch);
                        Ty::UNIT
                    }
                    Some(else_branch) => {
                        if let Some(expected) = expected {
                            self.expect(*else_branch, expected);
                        }
                        let else_ty = self.infer_expr(*else_branch);
                        self.diverges = cond_diverges || self.diverges && then_diverges;
                        if let Some(expected) = expected {
                            self.coerce(then_ty, expected, *then_branch);
                            self.coerce(else_ty, expected, *else_branch);
                            return expected;
                        }
                        if let Some(ptr) =
                            self.fn_lub(&[(*then_branch, then_ty), (*else_branch, else_ty)])
                        {
                            return ptr;
                        }
                        self.join(then_ty, else_ty, (*then_branch, *else_branch))
                    }
                }
            }
            Expr::Loop {
                body: loop_body,
                source,
            } => {
                // A `loop`'s `break` values are coercion sites for the
                // type its context wants, if it is known.
                let ty = match source {
                    LoopSource::While | LoopSource::For => Ty::UNIT,
                    LoopSource::Loop | LoopSource::Block => match self.coercion_target(id) {
                        Some(expected) => expected,
                        None => self.new_var(false, self.range(id)),
                    },
                };
                // A `for` loop's body must be `()`, where it is written.
                if let Some((inner, _)) = self.body.for_loop_match(id) {
                    self.unit_matches.insert(inner);
                }
                self.loops.insert(
                    id,
                    LoopState {
                        ty,
                        broken: false,
                        source: *source,
                    },
                );
                if *source == LoopSource::Block {
                    self.expect(*loop_body, ty);
                }
                let body_ty = self.infer_expr(*loop_body);
                self.coerce(
                    body_ty,
                    if *source == LoopSource::Block {
                        ty
                    } else {
                        Ty::UNIT
                    },
                    *loop_body,
                );
                let state = self.loops.remove(id).expect("inserted above");
                // What follows is reached by a `break`.
                self.diverges &= *source == LoopSource::Block && !state.broken;
                match source {
                    LoopSource::While | LoopSource::For => Ty::UNIT,
                    // A `loop` that nothing breaks out of never finishes.
                    LoopSource::Block if state.broken || self.shallow(body_ty) != Ty::NEVER => ty,
                    LoopSource::Block => Ty::NEVER,
                    LoopSource::Loop if state.broken => ty,
                    LoopSource::Loop => Ty::NEVER,
                }
            }
            Expr::Break { value, target } => {
                let state = target.and_then(|t| self.loops.get(t).copied());
                if let (Some(value), Some(state)) = (*value, state)
                    && matches!(state.source, LoopSource::Loop | LoopSource::Block)
                {
                    self.expect(value, state.ty);
                }
                let value_ty = value.map(|v| self.infer_expr(v));
                if let (Some(target), Some(state)) = (*target, state) {
                    if state.source == LoopSource::While && value.is_some() {
                        self.error(self.range(id), "`break` with value from a `while` loop");
                    } else if state.source == LoopSource::For && value.is_some() {
                        self.error(self.range(id), "`break` with value from a `for` loop");
                    } else {
                        self.coerce(value_ty.unwrap_or(Ty::UNIT), state.ty, value.unwrap_or(id));
                    }
                    if let Some(state) = self.loops.get_mut(target) {
                        state.broken = true;
                    }
                }
                Ty::NEVER
            }
            Expr::Continue { .. } => Ty::NEVER,
            Expr::Return { value } => {
                let ty = match value {
                    Some(value) => {
                        self.expect(*value, self.ret);
                        self.infer_expr(*value)
                    }
                    None => Ty::UNIT,
                };
                self.coerce(ty, self.ret, value.unwrap_or(id));
                Ty::NEVER
            }
            Expr::Call { callee, args } => self.infer_call(id, *callee, &self.body.lists[*args]),
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.infer_method_call(id, *receiver, *method, &self.body.lists[*args]),
            Expr::Ref { mutable, expr } => {
                // What the context wants a reference to is what it wants
                // of the operand, as in rustc's `check_expr_addr_of`.
                if let Some(expected) = self.expected.get(id).copied()
                    && let TyKind::Ref(_, pointee) = self.shallow(expected).kind()
                    && (!self.is_unsized(pointee)
                        || matches!(
                            self.body.exprs[self.blame(*expr)],
                            Expr::Array(_) | Expr::Repeat { .. } | Expr::Closure { .. }
                        ))
                {
                    self.expect(*expr, pointee);
                }
                let ty = self.infer_expr(*expr);
                if self.in_static_mut(*expr) {
                    self.static_mut_ref(id, *mutable);
                }
                if *mutable {
                    self.mutable_place(*expr, false, self.range(id));
                }
                let m = if *mutable {
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                Ty::new(TyKind::Ref(m, ty))
            }
            Expr::RawRef { mutable, expr } => {
                // A raw pointer to a whole static is made without using it,
                // and so is safe, as in rustc.
                let of_static = matches!(body.exprs[*expr], Expr::Path(Res::Static(_)));
                self.unsafe_depth += u32::from(of_static);
                let ty = self.infer_expr(*expr);
                self.unsafe_depth -= u32::from(of_static);
                if !self.is_place_expr(*expr) {
                    self.error(self.range(*expr), "cannot take address of a temporary");
                    return Ty::ERROR;
                }
                let m = if *mutable {
                    self.mutable_place(*expr, false, self.range(id));
                    Mutability::Mut
                } else {
                    Mutability::Not
                };
                Ty::raw_ptr(m, ty)
            }
            Expr::Unary { op, operand } => {
                let ty = self.infer_expr(*operand);
                if *op == UnaryOp::Deref {
                    return self.infer_deref(id, ty);
                }
                if matches!(self.shallow(ty).kind(), TyKind::Infer(var) if self.general_var(var)) {
                    self.select_obligations();
                }
                if let TyKind::Infer(var) = self.shallow(ty).kind()
                    && self.general_var(var)
                {
                    self.annotations_needed(*operand, var, self.range(id));
                    return Ty::ERROR;
                }
                if let Some(ty) = self.overload_unary(id, *op, ty) {
                    return ty;
                }
                self.deferred.push(Deferred::Unary {
                    expr: id,
                    op: *op,
                    ty,
                });
                ty
            }
            Expr::Binary { op, lhs, rhs } => self.infer_binary(id, *op, *lhs, *rhs),
            Expr::Try { expr } => self.infer_try(id, *expr),
            Expr::Closure {
                params,
                param_types,
                ret,
                body: closure_body,
                is_move,
                ..
            } => self.infer_closure(
                id,
                &self.body.lists[*params],
                &self.body.lists[*param_types],
                *ret,
                *closure_body,
                *is_move,
            ),
            Expr::Cast { expr, ty } => {
                let to = self.resolve_body_type(*ty, true, false);
                if matches!(to.kind(), TyKind::FnPtr(_)) && self.is_closure(*expr) {
                    self.expect(*expr, to);
                }
                let from = self.infer_expr(*expr);
                // Rustc gives an unsuffixed literal the cast's numeric
                // expectation through parentheses, negation and bitwise not.
                let mut literal = *expr;
                while let Expr::Unary {
                    op: UnaryOp::Neg | UnaryOp::Not,
                    operand,
                } = body.exprs[literal]
                {
                    literal = operand;
                }
                if let Expr::Literal(Literal::Float { suffix: None, .. }) = body.exprs[literal]
                    && matches!(to.kind(), TyKind::Float(_))
                {
                    self.unify(from, to);
                }
                if matches!(
                    body.exprs[literal],
                    Expr::Literal(Literal::Int { suffix: None, .. })
                ) {
                    let integer = match to.kind() {
                        TyKind::Int(int) => Some(int),
                        TyKind::RawPtr(..) => Some(IntTy::Usize),
                        TyKind::Char => Some(IntTy::U8),
                        _ => None,
                    };
                    if let Some(integer) = integer {
                        self.unify(from, Ty::int(integer));
                    }
                }
                // A cast to a type that is not a scalar is a coercion, which
                // may fix what is not known yet, as in `[] as [u8; 0]`.
                if matches!(
                    to.kind(),
                    TyKind::Adt(..) | TyKind::Tuple(_) | TyKind::Array(..)
                ) && self.can_unify(from, to)
                {
                    self.unify(from, to);
                }
                // An explicit owner cast can unsize. Mark the operand so
                // MIR moves the owner through its unsizing.
                if self.owned_pointer_cast(from, to) && self.can_coerce(from, to, *expr) {
                    self.coerce(from, to, *expr);
                    return to;
                }
                // `&x as &dyn Tr`, `p as *const dyn Tr`: an unsizing
                // coercion.
                if let TyKind::Ref(_, object) | TyKind::RawPtr(_, object) = to.kind()
                    && (self.sigs.metadata(object) == crate::Metadata::VTable
                        || matches!(to.kind(), TyKind::RawPtr(..))
                            && match self.shallow(from).kind() {
                                TyKind::Ref(_, source) | TyKind::RawPtr(_, source) => {
                                    self.array_unsize(source, object).is_some()
                                }
                                _ => false,
                            })
                    && self.can_coerce(from, to, *expr)
                {
                    self.coerce(from, to, *expr);
                    return to;
                }
                // `r as *const T`: the coercion of a reference to a raw
                // pointer, which reborrows a `&mut`, then maybe a cast of
                // the pointer. A reference to an array may become a
                // pointer to its first element.
                self.infer_reference_to_raw_cast(*expr, from, to, false);
                // `&a as &[i32]`, `r as &T`: a coercion, as rustc tries
                // first. A placeholder may learn its pointee from later use.
                if let TyKind::Ref(_, pointee) = to.kind()
                    && !matches!(self.shallow(pointee).kind(), TyKind::Infer(_))
                    && self.can_coerce(from, to, *expr)
                {
                    self.coerce(from, to, *expr);
                    return to;
                }
                // `f as fn(i32) -> i32`: a coercion.
                if let TyKind::FnPtr(_) = to.kind() {
                    self.coerce(from, to, *expr);
                    return to;
                }
                let from = self.function_address_operand(id, *expr, from, to);
                self.deferred.push(Deferred::Cast { expr: id, from, to });
                to
            }
        }
    }

    fn owned_pointer_cast(&mut self, from: Ty, to: Ty) -> bool {
        let (from, to) = (self.shallow(from), self.shallow(to));
        crate::shared_pointees(self.items, from, to).is_some()
            || (flux_solve::box_pointee(from).is_some() && flux_solve::box_pointee(to).is_some())
            || self.pinned_pointees(from, to).is_some()
    }

    /// Reify a function item before exposing its address, preserving its
    /// machine signature and the concrete instance to emit.
    fn function_address_operand(&mut self, cast: ExprId, operand: ExprId, from: Ty, to: Ty) -> Ty {
        let to = self.shallow(to);
        if (to.as_int().is_some() || matches!(to.kind(), TyKind::RawPtr(..)))
            && let TyKind::FnDef(def) = self.shallow(from).kind()
        {
            let function = &self.items.functions[def.function];
            if function.intrinsic.is_some() {
                self.error(
                    self.range(cast),
                    "cannot take the address of a compiler intrinsic",
                );
                return Ty::ERROR;
            }
            if matches!(function.owner, Some(flux_hir::Owner::Trait(_)))
                && def
                    .args
                    .first()
                    .is_some_and(|&arg| self.shallow(arg).is_dyn())
            {
                self.error(
                    self.range(cast),
                    "function pointers to trait objects' methods are not supported yet",
                );
                return Ty::ERROR;
            }
            let pointer = Ty::new(TyKind::FnPtr(def.sig));
            self.reified.insert(operand, pointer);
            pointer
        } else {
            from
        }
    }

    /// `expr?`: the `Some` or `Ok` value of `expr`, an `Option` or a
    /// `Result`, whose `None` or `Err` the function returns, and so must
    /// return an `Option` or a `Result` too. The error of a `Result` is
    /// converted to the function's with `From::from`, as rustc's
    /// `FromResidual` impl for `Result` does. rustc's errors are those
    /// of the `Try` and `FromResidual` bounds its desugaring has.
    fn infer_try(&mut self, id: ExprId, operand: ExprId) -> Ty {
        let ty = self.infer_expr(operand);
        let ty = self.shallow(ty);
        let whole = self.range(id);
        let question = self.source_map.ops.get(id).copied().unwrap_or(whole);
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)).copied();
        let (option, result) = (lang("Option"), lang("Result"));
        let control_flow = lang("ControlFlow");
        let arg = |args: &[Ty], i: usize| args.get(i).copied().unwrap_or(Ty::ERROR);
        // What it breaks with: `None`, an error, or a `Break` value.
        let (output, residual) = match ty.kind() {
            TyKind::Adt(adt, args) if Some(adt.strukt) == option => {
                (arg(args, 0), TryResidual::Option)
            }
            TyKind::Adt(adt, args) if Some(adt.strukt) == result => {
                (arg(args, 0), TryResidual::Result(arg(args, 1)))
            }
            TyKind::Adt(adt, args) if Some(adt.strukt) == control_flow => {
                (arg(args, 1), TryResidual::Break(arg(args, 0)))
            }
            // `Poll<Result<T, E>>` gives `Poll<T>`, and
            // `Poll<Option<Result<T, E>>>` gives `Poll<Option<T>>`; both
            // break with the error.
            TyKind::Adt(adt, args) if Some(adt.strukt) == lang("Poll") => {
                let (some, inner) = self.polled_value(args, whole);
                match inner.kind() {
                    TyKind::Adt(r, r_args) if Some(r.strukt) == result => {
                        let mut value = arg(r_args, 0);
                        if let Some(option) = some {
                            value = Ty::adt(option.strukt, option.name, &[value]);
                        }
                        (
                            Ty::adt(adt.strukt, adt.name, &[value]),
                            TryResidual::Result(arg(r_args, 1)),
                        )
                    }
                    TyKind::Error => return Ty::ERROR,
                    _ => {
                        self.error(
                            whole,
                            "the `?` operator can only be applied to values that implement `Try`",
                        );
                        return Ty::ERROR;
                    }
                }
            }
            TyKind::Error => return Ty::ERROR,
            TyKind::Infer(var) if self.general_var(var) => {
                self.annotations_needed(operand, var, self.range(operand));
                return Ty::ERROR;
            }
            _ => {
                self.error(
                    whole,
                    "the `?` operator can only be applied to values that implement `Try`",
                );
                return Ty::ERROR;
            }
        };
        match self.const_context {
            // Its `return` is not allowed where there is no function.
            Some(ConstContext::Const | ConstContext::Static) => {
                self.error(question, "return statement outside of function body");
                return output;
            }
            Some(context) => {
                let ty = self.describe(ty);
                self.error(whole, format!("`?` is not allowed on `{ty}` in {context}"));
                self.error(whole, "`Try` is not yet stable as a const trait");
                self.error(whole, "`FromResidual` is not yet stable as a const trait");
            }
            None => {}
        }
        // The closure's tail can determine the return type, including the
        // payload of a Poll already provided by its expected signature.
        self.pending_try_returns.push((id, residual, self.ret));
        if matches!(self.shallow(output).kind(), TyKind::Infer(_)) {
            self.try_outputs.push(output);
        }
        output
    }

    /// What a `Poll` with arguments `args` is ready with, and the
    /// `Option` around it if there is one, which `?` sees through.
    fn polled_value(&mut self, args: &[Ty], range: TextRange) -> (Option<crate::AdtId>, Ty) {
        let value = args.first().copied().unwrap_or(Ty::ERROR);
        let value = self.normalize(value, range);
        let value = self.shallow(value);
        match value.kind() {
            TyKind::Adt(adt, args)
                if self.items.lang_enums.get(&Symbol::intern("Option")) == Some(&adt.strukt) =>
            {
                let some = args.first().copied().unwrap_or(Ty::ERROR);
                let some = self.normalize(some, range);
                (Some(adt), self.shallow(some))
            }
            _ => (None, value),
        }
    }

    fn check_try_return(&mut self, id: ExprId, residual: TryResidual, ret: Ty) {
        let whole = self.range(id);
        let question = self.source_map.ops.get(id).copied().unwrap_or(whole);
        let lang = |name: &str| self.items.lang_enums.get(&Symbol::intern(name)).copied();
        let (option, result, control_flow) = (lang("Option"), lang("Result"), lang("ControlFlow"));
        let arg = |args: &[Ty], i: usize| args.get(i).copied().unwrap_or(Ty::ERROR);
        let ret = self.shallow(ret);
        let general = "the `?` operator can only be used in a function that returns `Result` or `Option` (or another type that implements `FromResidual`)";
        // `Poll<Result<_, E>>` and `Poll<Option<Result<_, E>>>` take an
        // error as the `Result` inside them does, and nothing else.
        let polled = match ret.kind() {
            TyKind::Adt(adt, args) if Some(adt.strukt) == lang("Poll") => {
                match self.polled_value(args, whole).1 {
                    ty if matches!(ty.kind(), TyKind::Adt(r, _) if Some(r.strukt) == result) => ty,
                    _ => ret,
                }
            }
            _ => ret,
        };
        if polled != ret && !matches!(residual, TryResidual::Result(_)) {
            self.error(question, general);
            return;
        }
        let ret = polled;
        let ret_adt = match ret.kind() {
            TyKind::Error => return,
            TyKind::Adt(adt, args) => Some((adt.strukt, args)),
            _ => None,
        };
        let in_control_flow = "the `?` operator can only be used on `ControlFlow`s in a function that returns `ControlFlow`";
        match (residual, ret_adt) {
            (TryResidual::Option, Some((s, _))) if Some(s) == option => {}
            (TryResidual::Break(b), Some((s, args))) if Some(s) == control_flow => {
                let wanted = arg(args, 0);
                if self.can_unify(b, wanted) {
                    self.unify(b, wanted);
                } else {
                    self.error(
                        question,
                        "the `?` operator in a function that returns `ControlFlow<B, _>` can only be used on other `ControlFlow<B, _>`s (with the same Break type)",
                    );
                }
            }
            (TryResidual::Break(_), Some((s, _))) if Some(s) == option => self.error(
                question,
                "the `?` operator can only be used on `Option`s in a function that returns `Option`",
            ),
            (TryResidual::Break(_), Some((s, _))) if Some(s) == result => self.error(
                question,
                "the `?` operator can only be used on `Result`s in a function that returns `Result`",
            ),
            (TryResidual::Option | TryResidual::Result(_), Some((s, _))) if Some(s) == control_flow => {
                self.error(question, in_control_flow)
            }
            (TryResidual::Result(error), Some((s, args))) if Some(s) == result => {
                let target = arg(args, 1);
                let from = self.items.lang_traits.get(&Symbol::intern("From")).copied();
                let function = from.and_then(|t| {
                    let f = self.items.traits[t].function(self.items, Symbol::intern("from"))?;
                    Some((t, f))
                });
                if let Some((t, function)) = function {
                    let trait_ref = crate::TraitRef {
                        trait_: t,
                        name: self.items.traits[t].name,
                        args: Ty::list(&[error]),
                    };
                    self.register(
                        trait_ref.with_self(target),
                        question,
                        solve::ObligationKind::QuestionMark { target },
                    );
                    self.try_conversions.insert(id, (function, vec![target, error]));
                    self.select_obligations();
                }
            }
            (TryResidual::Option, Some((s, _))) if Some(s) == result => self.error(
                question,
                "the `?` operator can only be used on `Result`s, not `Option`s, in a function that returns `Result`",
            ),
            (TryResidual::Result(_), Some((s, _))) if Some(s) == option => self.error(
                question,
                "the `?` operator can only be used on `Option`s, not `Result`s, in a function that returns `Option`",
            ),
            _ => self.error(question, general),
        }
    }

    /// `match scrutinee { arms }`: the arms' common type, where `!` arms
    /// take the others'.
    fn infer_match(&mut self, id: ExprId, scrutinee: ExprId, arms: &[flux_hir::MatchArm]) -> Ty {
        let ty = self.infer_expr(scrutinee);
        let expected = self.expected.get(id).copied();
        // The arms are coercion sites for the type the context wants, if
        // it is known, and otherwise for the type of the arms before them
        // (rustc's `CoerceMany`).
        let target = self.coercion_target(id);
        let mut result: Option<Ty> = None;
        let mut values = Vec::new();
        let mut diverges = false;
        let scrutinee_diverges = self.diverges;
        let mut arms_diverge = true;
        // Whether an arm was coerced to the type of those before it.
        let mut coerced = false;
        // As rustc's `CoerceMany`, once an arm does not fit, the match's
        // type is an error, which the arms after it are not reported for.
        let mut failed = false;
        for arm in arms {
            self.diverges = false;
            self.check_pat(arm.pat, ty, false);
            self.mutable_pattern_place(arm.pat, scrutinee);
            if let Some(guard) = arm.guard {
                let guard_ty = self.infer_expr(guard);
                self.coerce(guard_ty, Ty::BOOL, guard);
            }
            if let Some(expected) = expected {
                self.expect(arm.body, expected);
            }
            let arm_ty = self.infer_expr(arm.body);
            arms_diverge &= self.diverges;
            if self.unit_matches.contains(&id) {
                self.coerce(arm_ty, Ty::UNIT, arm.body);
                result = Some(Ty::UNIT);
                continue;
            }
            if self.shallow(arm_ty) == Ty::NEVER {
                diverges = true;
                continue;
            }
            if failed {
                continue;
            }
            values.push((arm.body, arm_ty));
            if let Some(target) = target {
                if result.is_none() {
                    let before = self.diagnostics.len();
                    self.coerce(arm_ty, target, arm.body);
                    failed = self.diagnostics.len() > before;
                    result = Some(if failed { Ty::ERROR } else { target });
                    continue;
                }
            } else if values.len() > 1
                && let Some(ptr) = self.fn_lub(&values)
            {
                result = Some(ptr);
                continue;
            }
            match result {
                None => result = Some(arm_ty),
                Some(first) => {
                    let unified = if self.can_unify(first, arm_ty) {
                        self.unify(first, arm_ty);
                        let tail = self.blame(arm.body);
                        if matches!(self.shallow(first).kind(), TyKind::Ref(Mutability::Mut, _))
                            && self.reborrows.get(tail).is_none()
                            && self.unsizes.get(tail).is_none()
                        {
                            // The previous arm supplies a coercion target,
                            // even when the new arm has the same erased type.
                            self.coerce(arm_ty, first, arm.body);
                        }
                        true
                    } else if self.can_coerce(arm_ty, first, arm.body) {
                        self.coerce(arm_ty, first, arm.body);
                        coerced = true;
                        true
                    } else if target.is_none()
                        && !coerced
                        && values[..values.len() - 1]
                            .iter()
                            .all(|&(e, t)| self.can_coerce(t, arm_ty, e))
                    {
                        // The arms before coerce to this one's type.
                        for &(e, t) in &values[..values.len() - 1] {
                            self.coerce(t, arm_ty, e);
                        }
                        coerced = true;
                        result = Some(arm_ty);
                        true
                    } else {
                        self.unify(first, arm_ty)
                    };
                    if !unified {
                        let (a, b) = (self.describe(first), self.describe(arm_ty));
                        self.error(
                            self.range(arm.body),
                            format!(
                                "`match` arms have incompatible types: expected `{a}`, found `{b}`"
                            ),
                        );
                        failed = true;
                        result = Some(Ty::ERROR);
                    }
                }
            }
        }
        self.diverges = scrutinee_diverges || arms_diverge;
        let Some(result) = result else {
            return Ty::NEVER;
        };
        // A diverging arm coerces to the common result type. Connecting
        // those coercions allows an otherwise unconstrained result to use
        // never-type fallback.
        if diverges && matches!(self.shallow(result).kind(), TyKind::Infer(_)) {
            self.diverging_match_outputs.push(result);
        }
        result
    }

    fn infer_block(&mut self, stmts: &[Stmt], tail: Option<ExprId>) -> Ty {
        let context = self.const_context;
        for stmt in stmts {
            if self.diverges {
                self.const_context = None;
            }
            match *stmt {
                Stmt::Let {
                    pat,
                    ty,
                    init,
                    else_branch,
                } => {
                    let declared = ty.map(|ty| self.resolve_body_type(ty, true, false));
                    if let (Some(written), Some(declared)) = (ty, declared) {
                        self.let_annotations.insert(pat, (written, declared));
                    }
                    let ty = match (declared, init) {
                        (Some(declared), Some(init)) => {
                            self.expect(init, declared);
                            let ty = self.infer_expr(init);
                            self.coerce(ty, declared, init);
                            declared
                        }
                        (None, Some(init)) => {
                            let ty = self.infer_expr(init);
                            if self.shallow(ty) == Ty::NEVER {
                                let binding_ty = self.new_var(false, self.range(init));
                                self.coerce(ty, binding_ty, init);
                                binding_ty
                            } else {
                                ty
                            }
                        }
                        (Some(declared), None) => declared,
                        (None, None) => {
                            let range = self.source_map.pats.get(pat).copied();
                            self.new_var(false, range.unwrap_or_default())
                        }
                    };
                    self.plain_let = else_branch.is_none();
                    self.check_pat(pat, ty, init.is_none());
                    self.plain_let = false;
                    if let Some(init) = init {
                        self.mutable_pattern_place(pat, init);
                    }
                    if let Some(else_branch) = else_branch {
                        self.expect(else_branch, Ty::NEVER);
                        let diverges = self.diverges;
                        let else_ty = self.infer_expr(else_branch);
                        self.diverges = diverges;
                        if matches!(self.shallow(else_ty).kind(), TyKind::Infer(_)) {
                            self.unify(else_ty, Ty::NEVER);
                        }
                        if !matches!(self.shallow(else_ty).kind(), TyKind::Never | TyKind::Error) {
                            let found = self.describe(else_ty);
                            self.error(
                                self.range(else_branch),
                                format!("`else` clause of `let...else` does not diverge: expected `!`, found `{found}`"),
                            );
                        }
                    }
                }
                Stmt::Expr {
                    expr,
                    has_semicolon,
                } => {
                    let ty = self.infer_expr(expr);
                    // A block-like statement without `;` must be `()`.
                    if !has_semicolon {
                        self.coerce(ty, Ty::UNIT, expr);
                    }
                }
            }
        }
        if self.diverges {
            self.const_context = None;
        }
        let ty = match tail {
            Some(tail) => self.infer_expr(tail),
            None if self.diverges => Ty::NEVER,
            None => Ty::UNIT,
        };
        self.const_context = context;
        ty
    }

    /// Where `values` are function items of different functions, or
    /// closures of different expressions (or both), their common
    /// function pointer type, which each coerces to (rustc's least upper
    /// bound); `None` otherwise.
    fn fn_lub(&mut self, values: &[(ExprId, Ty)]) -> Option<Ty> {
        let mut found = Vec::new();
        for &(expr, ty) in values {
            let ty = self.shallow(ty);
            match ty.kind() {
                TyKind::FnDef(_) | TyKind::Closure(..) => found.push((expr, ty)),
                TyKind::Never => {}
                _ => return None,
            }
        }
        let &(_, first) = found.first()?;
        let same = |a: Ty, b: Ty| match (a.kind(), b.kind()) {
            (TyKind::FnDef(x), TyKind::FnDef(y)) => x.function == y.function,
            (TyKind::Closure(x, _), TyKind::Closure(y, _)) => x == y,
            _ => false,
        };
        if found.iter().all(|&(_, ty)| same(ty, first)) {
            return None;
        }
        let is_unsafe = found
            .iter()
            .any(|(_, ty)| matches!(ty.kind(), TyKind::FnDef(def) if self.items.functions[def.function].is_unsafe || !self.can_reify_function_features(def.function)));
        // The signature of the first function item, or else the first
        // closure's.
        let sig = found.iter().find_map(|(_, ty)| match ty.kind() {
            TyKind::FnDef(def) => Some(def.sig),
            _ => None,
        });
        let from_closures = sig.is_none();
        let sig = match sig {
            Some(sig) => sig,
            None => {
                let TyKind::Closure(_, args) = first.kind() else {
                    return None;
                };
                let parts = crate::ClosureArgs::split(args);
                let TyKind::Tuple(params) = self.shallow(parts.params()).kind() else {
                    return None;
                };
                crate::FnSigTy::new(params, parts.ret(), false)
            }
        };
        let mut sig = crate::FnSigTy { is_unsafe, ..sig };
        if sig.regions.is_none() && !sig.inputs_output.iter().any(|ty| ty.has_infer()) {
            // A join of distinct function items can retain a shared binder
            // shape, including repeated lifetimes within one input type.
            // Leave joins without an identical source recipe to coercion.
            let mut recipes = found.iter().map(|&(_, ty)| {
                let TyKind::FnDef(def) = ty.kind() else {
                    return None;
                };
                self.inferred_item_pointer_regions(sig, def.function, def.args)
            });
            let fixed_inherent_owner = |ty: Ty| {
                let TyKind::FnDef(def) = ty.kind() else {
                    return false;
                };
                let Some(flux_hir::Owner::Impl(owner)) = self.items.functions[def.function].owner
                else {
                    return false;
                };
                self.items.impls[owner].trait_ref.is_none()
                    && def.owner_lifetimes != 0
                    && def
                        .args
                        .iter()
                        .all(|&ty| crate::regions::slots(self.items, ty) == 0)
            };
            if let Some(Some(recipe)) = recipes.next()
                && (recipe.free == 0 || found.iter().all(|&(_, ty)| fixed_inherent_owner(ty)))
                && recipes.all(|next| next == Some(recipe))
            {
                sig.regions = Some(recipe);
            }
        }
        let ptr = if from_closures && !sig.inputs_output.iter().any(|ty| ty.has_infer()) {
            self.closure_pointer_type(sig)
        } else {
            let ptr = Ty::new(TyKind::FnPtr(sig));
            if from_closures {
                self.inferred_closure_pointers.insert(ptr);
            } else if sig.inputs_output.iter().any(|ty| ty.has_infer())
                && let Some(defs) = found
                    .iter()
                    .map(|&(expr, ty)| match ty.kind() {
                        TyKind::FnDef(def)
                            if self.body.inferred_function_path(expr) == Some(def.function)
                                && self.items.functions[def.function].owner.is_none() =>
                        {
                            Some(def)
                        }
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
            {
                self.inferred_item_pointers.insert(ptr, defs);
            }
            ptr
        };
        for (expr, ty) in found {
            self.coerce(ty, ptr, expr);
        }
        Some(ptr)
    }

    /// Give input-only closure pointers independent binders for their inferred
    /// lifetimes. The borrow checker proves each closure against those binders.
    fn closure_pointer_type(&self, sig: crate::FnSigTy) -> Ty {
        if crate::regions::slots(self.items, sig.ret()) != 0
            || sig
                .inputs_output
                .iter()
                .any(|ty| ty.has_params() || ty.has_aliases() || ty.has_opaques() || ty.has_error())
        {
            return Ty::new(TyKind::FnPtr(sig));
        }
        let mut bound = 0;
        let rows: Vec<Vec<_>> = sig
            .inputs_output
            .iter()
            .map(|&ty| {
                let start = bound;
                bound += crate::regions::slots(self.items, ty) as u32;
                (start..bound).map(crate::FnRegion::Bound).collect()
            })
            .collect();
        let regions = (bound != 0).then(|| crate::FnPtrRegions::intern(bound, 0, &rows, &[]));
        Ty::new(TyKind::FnPtr(crate::FnSigTy { regions, ..sig }))
    }

    /// Owner lifetimes and generic argument regions are fixed when selecting
    /// the function item. Independent signature loans still vary per call.
    fn inferred_item_pointer_regions(
        &self,
        sig: crate::FnSigTy,
        function: FunctionId,
        args: &[Ty],
    ) -> Option<&'static crate::FnPtrRegions> {
        use crate::FnRegion;
        use crate::regions::{CallbackBinder, Region, instantiate, slots};

        let regions = self.sigs.regions.fns.get(function)?;
        let source = self.sigs.fns.get(function)?;
        if regions.callback_binder != CallbackBinder::Independent
            || regions.owner
                != crate::regions::function_item_owner_lifetimes(self.items, self.sigs, function)
            || regions.selected_inputs.iter().any(|row| !row.is_empty())
            || source.params.len() != sig.params().len()
            || args
                .iter()
                .chain(sig.inputs_output)
                .any(|ty| ty.has_params() || ty.has_aliases() || ty.has_opaques() || ty.has_error())
        {
            return None;
        }

        let owner = regions.owner;
        let mut free = owner;
        let arg_rows: Vec<_> = args
            .iter()
            .map(|&ty| {
                let start = free;
                free += slots(self.items, ty) as u32;
                (start..free)
                    .map(|i| Some(FnRegion::Free(i)))
                    .collect::<Vec<_>>()
            })
            .collect();
        let total = regions.names.len() as u32;
        let bound = total.checked_sub(owner)?;
        let mut map = |region| match region {
            Region::Static => Some(FnRegion::Static),
            Region::Param(i) if i < owner => Some(FnRegion::Free(i)),
            Region::Param(i) if i < total => Some(FnRegion::Bound(i - owner)),
            _ => None,
        };
        let mut rows = Vec::new();
        for ((&ty, own), &target) in source
            .params
            .iter()
            .chain([&source.ret])
            .zip(
                regions
                    .params
                    .iter()
                    .map(AsRef::as_ref)
                    .chain([regions.ret.as_ref()]),
            )
            .zip(sig.inputs_output)
        {
            if ty.has_aliases() || ty.subst(args) != target || own.len() != slots(self.items, ty) {
                return None;
            }
            let mut row = Vec::new();
            instantiate(
                self.items,
                ty,
                own,
                &mut map,
                &|i| arg_rows[i as usize].clone(),
                &mut row,
            );
            let row = row.into_iter().collect::<Option<Vec<_>>>()?;
            if row.len() != slots(self.items, target) {
                return None;
            }
            rows.push(row);
        }
        ((bound != 0 || free != 0) && rows.len() == sig.inputs_output.len())
            .then(|| crate::FnPtrRegions::intern(bound, free, &rows, &[]))
    }

    fn finish_inferred_item_pointer(
        &self,
        mut sig: crate::FnSigTy,
        defs: &[crate::FnDefTy],
        args: &[Vec<Ty>],
    ) -> Ty {
        let mut recipes = defs
            .iter()
            .zip(args)
            .map(|(def, args)| self.inferred_item_pointer_regions(sig, def.function, args));
        if let Some(Some(first)) = recipes.next()
            && first.free != 0
            && recipes.all(|recipe| recipe == Some(first))
        {
            sig.regions = Some(first);
        }
        Ty::new(TyKind::FnPtr(sig))
    }

    /// The type the context of `expr` wants, as the target of coercions
    /// of the values it may take (an `if`'s or `match`'s branches, a
    /// `loop`'s `break`s), if it is known.
    fn coercion_target(&mut self, expr: ExprId) -> Option<Ty> {
        let expected = self.expected.get(expr).copied()?;
        match self.shallow(expected).kind() {
            TyKind::Infer(_) | TyKind::Error => None,
            _ => Some(expected),
        }
    }

    /// The type of an `if` with both branches: the branches' common type,
    /// where a `!` branch takes the other's type, and otherwise one
    /// branch may be coerced to the other's type (rustc's least upper
    /// bound): the `else` branch to the `then` branch's, or if not, the
    /// reverse.
    fn join(
        &mut self,
        then_ty: Ty,
        else_ty: Ty,
        (then_branch, else_branch): (ExprId, ExprId),
    ) -> Ty {
        if self.shallow(then_ty) == Ty::NEVER {
            return else_ty;
        }
        if self.shallow(else_ty) == Ty::NEVER {
            return then_ty;
        }
        let unified = if self.can_unify(then_ty, else_ty) {
            self.unify(then_ty, else_ty)
        } else if self.can_coerce(else_ty, then_ty, else_branch) {
            self.coerce(else_ty, then_ty, else_branch);
            return then_ty;
        } else if self.can_coerce(then_ty, else_ty, then_branch) {
            self.coerce(then_ty, else_ty, then_branch);
            return else_ty;
        } else {
            self.unify(then_ty, else_ty)
        };
        if unified {
            return then_ty;
        }
        let (a, b) = (self.describe(then_ty), self.describe(else_ty));
        self.error(
            self.range(self.blame(else_branch)),
            format!("`if` and `else` have incompatible types: `{a}` and `{b}`"),
        );
        Ty::ERROR
    }

    fn infer_args(&mut self, args: &[ExprId]) {
        for &arg in args {
            self.infer_expr(arg);
        }
    }

    /// Const argument types/values are resolved by the existing body retry.
    /// Do not normalize signatures or search impls with their error placeholders.
    fn pending_const_arguments(&self, args: &[Ty]) -> bool {
        args.iter().any(|ty| ty.has_error())
            && (!self.lens.missing.borrow().is_empty()
                || !self.lens.new_arg_tys.borrow().is_empty())
    }

    /// A direct conversion into an unsized owner can use the expected
    /// type once the argument establishes that conversion. Otherwise the
    /// argument can still select a sized owner before unsizing.
    fn constrain_from_result(&mut self, call: ExprId, function: FunctionId, sig: &FnSig) {
        let data = &self.items.functions[function];
        let Some(flux_hir::Owner::Trait(trait_)) = data.owner else {
            return;
        };
        if !self.items.traits[trait_]
            .lang
            .is_some_and(|lang| lang.as_str() == "From")
        {
            return;
        }
        let ([source], Some(&expected)) = (sig.params.as_ref(), self.expected.get(call)) else {
            return;
        };
        let result = self.shallow(sig.ret);
        let expected = self.known(expected);
        let Some((wanted, actual)) = flux_solve::box_pointee(expected)
            .zip(flux_solve::box_pointee(result))
            .or_else(|| crate::shared_pointees(self.items, expected, result))
        else {
            return;
        };
        if !self.sigs.is_unsized(wanted) || !matches!(self.shallow(actual).kind(), TyKind::Infer(_))
        {
            return;
        }
        let source = self.known(*source);
        if source.has_error() || expected.has_infer() || expected.has_error() {
            return;
        }
        let goal = crate::TraitRef {
            trait_,
            name: self.items.traits[trait_].name,
            args: Ty::list(&[source]),
        }
        .with_self(expected);
        if source.has_infer() {
            // An argument's outer type can identify a unique conversion
            // even while its type arguments are still being inferred. Pass
            // the selected input back to the nested expression.
            if !matches!(source.kind(), TyKind::Infer(_))
                && let Some(input) = self.unique_trait_argument(goal, source)
                && self.probe(|cx| cx.unify(result, expected) && cx.unify(source, input))
            {
                self.unify(result, expected);
                self.unify(source, input);
            }
            return;
        }
        let proof = flux_solve::traits::RigidSolver::new(
            self.items,
            self.sigs,
            &self.param_env,
            &self.env_projections,
            &self.unsized_params,
        );
        if proof.holds(goal, &mut Vec::new()) {
            self.unify(result, expected);
        }
    }

    /// The variant that `expr`, a path through a type (`Self::Out::V`),
    /// names if `receiver`, that type, is an enum with a variant `name`,
    /// and `receiver` normalized. Reports what the path may not do.
    fn resolve_assoc_variant(
        &mut self,
        expr: ExprId,
        receiver: Ty,
        name: Symbol,
    ) -> Option<(StructId, u32, Ty)> {
        let items = self.items;
        let target = self.normalize(receiver, self.range(expr));
        let target = self.shallow(target);
        let TyKind::Adt(adt, _) = target.kind() else {
            return None;
        };
        let strukt = adt.strukt;
        let variant = items.structs[strukt].variant_named(name)?;
        // A non-exhaustive variant's constructor function is private to its
        // crate; the variant itself is not, so a unit variant can be named.
        if items.structs[strukt].variant(variant).kind == StructKind::Tuple
            && !self.const_pats.contains(&expr)
            && items.externally_non_exhaustive_variant(strukt, variant, self.module)
        {
            let fields = flux_solve::substituted_variant_fields(self.sigs, target, variant);
            let sig = crate::FnSigTy::new(fields.unwrap_or_default(), target, false);
            let sig = self.describe_sig(sig);
            self.error(
                self.range(expr),
                format!("type `{sig} {{{name}}}` is private"),
            );
        }
        if let Some(written) = (self.body.generic_args.get(expr)).and_then(|g| g.item.as_ref())
            && (!written.types.is_empty() || !written.lifetimes.is_empty())
        {
            self.error(written.range, "type arguments are not allowed on this type");
        }
        Some((strukt, variant, target))
    }

    /// Reports a call of `callee` with `got` arguments for its `want`
    /// parameters, if it may not have that many.
    fn check_arity(
        &mut self,
        range: TextRange,
        callee: &str,
        (want, got): (usize, usize),
        is_variadic: bool,
    ) {
        if got == want || is_variadic && got > want {
            return;
        }
        let at_least = if is_variadic { "at least " } else { "" };
        let verb = if got == 1 { "was" } else { "were" };
        self.error(
            range,
            format!(
                "this {callee} takes {at_least}{want} argument{} but {got} argument{} {verb} supplied",
                plural(want),
                plural(got)
            ),
        );
    }

    fn report_non_const_call(
        &mut self,
        function: FunctionId,
        range: TextRange,
        context: ConstContext,
    ) {
        let data = &self.items.functions[function];
        let what = function_kind(data);
        let name = self.items.function_path(data);
        self.error(
            range,
            format!("cannot call non-const {what} `{name}` in {context}"),
        );
    }

    fn infer_call(&mut self, id: ExprId, callee: ExprId, args: &[ExprId]) -> Ty {
        let found = match self.body.exprs[callee] {
            Expr::Path(Res::Function(function)) => self.select_path_fn(callee, function),
            Expr::Path(Res::Assoc { ty, trait_, name }) => {
                let receiver = ty.map(|written| self.resolve_assoc_self(callee, written));
                if trait_.is_none()
                    && let Some(receiver) = receiver
                    && let Some((strukt, variant, target)) =
                        self.resolve_assoc_variant(callee, receiver, name)
                {
                    self.associated_variants.insert(id, (strukt, variant));
                    return self.infer_constructor(id, callee, strukt, variant, args, Some(target));
                }
                match self.resolve_assoc(callee, receiver, trait_, name) {
                    Some((AssocItem::Function(f), target, trait_args)) => {
                        Some((f, target, trait_args))
                    }
                    Some((AssocItem::Const(c), target, trait_args)) => {
                        let ty = self.instantiate_const(callee, c, target, trait_args.as_deref());
                        self.expr_types.insert(callee, ty);
                        return self.call_inferred_value(id, callee, ty, args);
                    }
                    None => None,
                }
            }
            Expr::Path(Res::Struct(strukt)) => {
                return self.infer_constructor(id, callee, strukt, 0, args, None);
            }
            Expr::Path(Res::Variant(strukt, variant)) => {
                return self.infer_constructor(id, callee, strukt, variant, args, None);
            }
            Expr::Path(Res::Err) | Expr::Missing => None,
            _ => {
                let ty = self.infer_expr(callee);
                return self.call_inferred_value(id, callee, ty, args);
            }
        };
        let Some((function, target, trait_args)) = found else {
            self.infer_args(args);
            return Ty::ERROR;
        };
        let data = &self.items.functions[function];
        if flux_solve::traits::is_destructor(self.items, function) {
            self.error(self.range(callee), "explicit use of destructor method");
        }
        self.check_fn_trait_method(function, self.range(callee));
        let name = function_name(self.items, function);
        let generic_args = self.instantiate_fn(
            callee,
            function,
            target,
            trait_args.as_deref(),
            self.range(callee),
        );
        if self.pending_const_arguments(&generic_args) {
            self.infer_args(args);
            return Ty::ERROR;
        }
        let sig = &self.instance_sig(function, &generic_args);
        let awaits = data.intrinsic == Some(flux_hir::Intrinsic::CoroutineAwait);
        if !awaits {
            self.meet_expectation(id, sig.ret, &sig.params);
        }
        // What the function's own arguments make of its return type must
        // meet its structs' bounds; its block's were checked with it.
        let first_own = flux_solve::traits::owner_param_count(self.items, data.owner) as u32;
        let ret = self.sigs.fns[function].ret;
        if (first_own..first_own + data.generics.len() as u32)
            .any(|i| crate::constrains_param(ret, i))
        {
            self.register_wf(sig.ret, self.range(id), false);
        }
        self.check_arity(
            self.range(callee),
            "function",
            (sig.params.len(), args.len()),
            data.is_variadic,
        );
        let at = self.source_map.segments.get(callee).copied();
        let at = at.unwrap_or_else(|| self.range(callee));
        if data.intrinsic != Some(flux_hir::Intrinsic::CoroutineNew)
            || !matches!(args, [closure] if self.closure_hints.get(*closure).is_some())
        {
            self.hint_closure_args(function, &generic_args, &sig.params, args, at);
        }
        self.hint_unsizing_constructor(id, sig.ret, &sig.params, args);
        // Closures last, as rustc checks them, so that the other
        // arguments may tell their parameters' types.
        for closures in [false, true] {
            // What can be selected first, as for method calls.
            if closures {
                self.constrain_from_result(id, function, sig);
                let segment = self.source_map.segments.get(callee).copied();
                let site = CallSite {
                    callee: segment.unwrap_or_else(|| self.range(callee)),
                    whole: self.range(id),
                    receiver: None,
                    args,
                    qself: self.qself_range(callee),
                    expr: callee,
                };
                let known = match self.body.exprs[callee] {
                    // `S::f`, `<S>::f`: found on a type written in the path.
                    Expr::Path(Res::Assoc { ty: Some(_), .. }) => target,
                    _ => target.filter(|_| {
                        self.body
                            .generic_args
                            .get(callee)
                            .is_some_and(|g| g.ty.is_some())
                    }),
                };
                self.register_call_bounds(function, &generic_args, site, known);
                if args.iter().any(|&arg| self.is_closure(arg)) {
                    self.select_obligations();
                }
            }
            for (i, &arg) in args.iter().enumerate() {
                if self.is_closure(arg) != closures {
                    continue;
                }
                if let Some(&param) = sig.params.get(i) {
                    self.expect(arg, param);
                }
                let ty = self.infer_expr(arg);
                match sig.params.get(i) {
                    Some(&param) => {
                        self.hint_trait_argument(function, i, &generic_args, ty, param);
                        self.coerce_call_argument(ty, param, arg, function, i);
                    }
                    None if data.is_variadic => {
                        self.deferred.push(Deferred::VariadicArg { expr: arg, ty });
                    }
                    None => {}
                }
            }
        }
        if self.function_needs_unsafe(function, callee) && self.unsafe_depth == 0 {
            self.error(
                self.range(id),
                format!("call to unsafe function `{name}` is unsafe and requires unsafe function or block"),
            );
        }
        self.check_signature_privacy(sig, id);
        let of_trait = matches!(data.owner, Some(flux_hir::Owner::Trait(_)));
        if let Some(context) = self.const_context
            && (data.const_unstable || of_trait)
        {
            self.deferred.push(Deferred::ConstUnstable {
                function,
                args: Ty::list(&generic_args),
                call: self.range(id),
                whole: self.range(id),
                context,
            });
        } else if let Some(context) = self.const_context
            && !data.is_const
        {
            self.report_non_const_call(function, self.range(id), context);
        }
        if awaits {
            // The awaited future decides its output. A diverging output
            // coerces to the expectation after that projection is selected.
            self.select_obligations();
        }
        sig.ret
    }

    /// The type of a path to `function`, used as a value rather than
    /// called: its function item type, with the generic arguments the
    /// path gives or new variables, whose bounds must hold, as at a call.
    fn fn_item(
        &mut self,
        expr: ExprId,
        function: FunctionId,
        target: Option<Ty>,
        trait_args: Option<Vec<Ty>>,
    ) -> Ty {
        let items = self.items;
        let data = &items.functions[function];
        if flux_solve::traits::is_destructor(items, function) {
            self.error(self.range(expr), "explicit use of destructor method");
        }
        let range = self.range(expr);
        let args = if let Some(ctor) = data.ctor {
            // A tuple constructor can name the ADT's arguments on its owner
            // segment, such as `Result::<T, E>::Ok`.
            let owner = target.unwrap_or_else(|| self.instantiate_struct(ctor, Some(expr), range));
            let TyKind::Adt(_, args) = owner.kind() else {
                return Ty::ERROR;
            };
            let args = args.to_vec();
            self.calls.insert(expr, (function, args.clone()));
            args
        } else {
            self.instantiate_fn(expr, function, target, trait_args.as_deref(), range)
        };
        let sig = self.instance_sig(function, &args).into_owned();
        let segment = self.source_map.segments.get(expr).copied();
        let site = CallSite {
            callee: segment.unwrap_or(range),
            whole: range,
            receiver: None,
            args: &[],
            qself: self.qself_range(expr),
            expr,
        };
        let known = match self.body.exprs[expr] {
            Expr::Path(Res::Assoc { ty: Some(_), .. }) => target,
            _ => target.filter(|_| {
                self.body
                    .generic_args
                    .get(expr)
                    .is_some_and(|g| g.ty.is_some())
            }),
        };
        self.register_call_bounds(function, &args, site, known);
        self.check_signature_privacy(&sig, expr);
        let name = Symbol::intern(&items.function_path(data));
        Ty::new(TyKind::FnDef(crate::FnDefTy {
            function,
            name,
            args: Ty::list(&args),
            owner_lifetimes: crate::regions::function_item_owner_lifetimes(
                items, self.sigs, function,
            ),
            early_lifetimes: crate::regions::method_early_lifetimes(items, self.sigs, function)
                .map_or(0, |indices| indices.len() as u32),
            sig: crate::FnSigTy {
                is_variadic: data.is_variadic,
                abi: data.abi,
                ..crate::FnSigTy::new(&sig.params, sig.ret, data.is_unsafe)
            },
        }))
    }

    fn call_inferred_value(&mut self, id: ExprId, callee: ExprId, ty: Ty, args: &[ExprId]) -> Ty {
        let (mut callable, _) = self.autoderef(ty);
        if let TyKind::Infer(var) = callable.kind()
            && self.general_var(var)
        {
            // A new constraint, such as the shape of a match pattern,
            // may have selected a conversion that supplies the callable.
            self.select_obligations();
            callable = self.autoderef(ty).0;
        }
        match callable.kind() {
            TyKind::FnDef(def) => self.call_value(id, callee, def.sig, Some(def.function), args),
            TyKind::FnPtr(sig) => self.call_value(id, callee, sig, None, args),
            TyKind::Infer(var) if self.general_var(var) => {
                self.annotations_needed(callee, var, self.range(callee));
                self.infer_args(args);
                Ty::ERROR
            }
            _ => self.infer_value_call(id, callee, ty, args),
        }
    }

    /// A call `id` of `callee`, a value of a function item's type (whose
    /// function is `function`) or a function pointer's, with signature
    /// `sig`.
    fn call_value(
        &mut self,
        id: ExprId,
        callee: ExprId,
        sig: crate::FnSigTy,
        function: Option<FunctionId>,
        args: &[ExprId],
    ) -> Ty {
        let params = sig.params();
        self.check_arity(
            self.range(callee),
            "function",
            (params.len(), args.len()),
            sig.is_variadic,
        );
        for (i, &arg) in args.iter().enumerate() {
            if let Some(&param) = params.get(i) {
                self.expect(arg, param);
            }
            let ty = self.infer_expr(arg);
            if let Some(&param) = params.get(i) {
                self.coerce(ty, param, arg);
                // A late-bound shared input permits capturing the referent
                // through a reborrow, as for a direct call.
                if function.is_none()
                    && matches!(param.kind(), TyKind::Ref(Mutability::Not, _))
                    && let Some(regions) = sig.regions
                    && matches!(
                        regions.inputs_output.get(i).and_then(|row| row.first()),
                        Some(crate::FnRegion::Bound(_))
                    )
                {
                    self.reborrow_captured_reference(ty, param, arg);
                }
            } else if sig.is_variadic {
                self.deferred.push(Deferred::VariadicArg { expr: arg, ty });
            }
        }
        if function.map_or(sig.is_unsafe, |function| {
            self.function_needs_unsafe(function, callee)
        }) && self.unsafe_depth == 0
        {
            let message = match function {
                Some(f) => format!(
                    "call to unsafe function `{}` is unsafe and requires unsafe function or block",
                    function_name(self.items, f)
                ),
                None => "call to unsafe function is unsafe and requires unsafe function or block"
                    .to_owned(),
            };
            self.error(self.range(id), message);
        }
        if let Some(context) = self.const_context {
            match function {
                Some(f) if !self.items.functions[f].is_const => {
                    self.report_non_const_call(f, self.range(id), context);
                }
                Some(_) => {}
                None => self.error(
                    self.range(id),
                    format!("function pointer calls are not allowed in {context}"),
                ),
            }
        }
        sig.ret()
    }

    /// The function a path names, `function` as resolved, and the type
    /// its block must be for, if the path says: of a generic struct's
    /// blocks with an associated function of one name, the one for that
    /// type. `None` if there is none (reported).
    fn select_path_fn(
        &mut self,
        callee: ExprId,
        function: FunctionId,
    ) -> Option<(FunctionId, Option<Ty>, Option<Vec<Ty>>)> {
        let items = self.items;
        let data = &items.functions[function];
        let target = self.path_target(callee, function);
        let segment = self.source_map.segments.get(callee).copied();
        let segment = segment.unwrap_or_else(|| self.range(callee));
        let mut hidden_match = false;
        let selected = match items.impl_of(function).and_then(|o| items.impls[o].target) {
            Some(target_struct @ flux_hir::ImplTarget::Struct(s))
                if !items.structs[s].generics.is_empty() =>
            {
                let candidates = items.assoc.get(&(target_struct, data.name));
                let candidates = candidates.map_or(&[][..], |v| v);
                let (visible, hidden): (Vec<_>, Vec<_>) = candidates
                    .iter()
                    .filter_map(|&item| match item {
                        flux_hir::AssocItem::Function(f) => Some(f),
                        flux_hir::AssocItem::Const(_) => None,
                    })
                    .partition(|&f| items.is_visible(items.functions[f].loc.vis, self.module));
                let found = self.select(visible.into_iter(), target);
                if matches!(found, Err(0)) {
                    hidden_match = self.select(hidden.into_iter(), target).is_ok();
                }
                found
            }
            _ => self.select(std::iter::once(function), target),
        };
        match selected {
            Ok(function) => Some((function, target, None)),
            Err(0) if hidden_match => {
                if items.is_visible(data.loc.vis, self.module) {
                    self.error(
                        segment,
                        format!("associated function `{}` is private", data.name),
                    );
                }
                None
            }
            Err(0) => {
                let message = self.not_found(target, data.name);
                self.error(segment, message);
                None
            }
            Err(_) => {
                self.error(segment, "multiple applicable items in scope");
                None
            }
        }
    }

    /// `<S as Tr>`'s `S` in a qualified path `callee`.
    fn qself_range(&self, callee: ExprId) -> Option<TextRange> {
        match self.body.exprs[callee] {
            Expr::Path(Res::Assoc {
                ty: Some(ty),
                trait_: Some(_),
                ..
            }) => self.source_map.types.get(ty).copied(),
            _ => None,
        }
    }

    /// A function may be called only where every struct in its signature
    /// is visible: `pub fn f() -> P` with a private `P` is callable only
    /// where `P` is.
    fn check_signature_privacy(&mut self, sig: &FnSig, call: ExprId) {
        fn structs(ty: Ty, out: &mut Vec<Ty>) {
            match ty.kind() {
                TyKind::Adt(_, args) => {
                    out.push(ty);
                    args.iter().for_each(|&a| structs(a, out));
                }
                TyKind::Tuple(elements) => elements.iter().for_each(|&e| structs(e, out)),
                TyKind::Ref(_, t)
                | TyKind::RawPtr(_, t)
                | TyKind::Array(t, _)
                | TyKind::Slice(t) => structs(t, out),
                _ => {}
            }
        }
        let mut found = Vec::new();
        for &ty in sig.params.iter().chain([&sig.ret]) {
            structs(ty, &mut found);
        }
        let hidden = found.into_iter().find(|&ty| match ty.kind() {
            TyKind::Adt(adt, _) => {
                !flux_solve::is_lang_struct(self.items, adt.strukt, "coroutine")
                    && !self
                        .items
                        .is_visible(self.items.structs[adt.strukt].loc.vis, self.module)
            }
            _ => false,
        });
        if let Some(ty) = hidden {
            let name = self.describe(ty);
            self.error(self.range(call), format!("type `{name}` is private"));
        }
    }

    /// `P(a, b)` or `E::V(a, b)`, a tuple struct's or variant's
    /// constructor.
    fn infer_constructor(
        &mut self,
        call: ExprId,
        callee: ExprId,
        strukt: StructId,
        variant: u32,
        args: &[ExprId],
        target: Option<Ty>,
    ) -> Ty {
        let def = self.items.structs[strukt].variant(variant);
        if def.enum_name.is_none() && self.items.externally_non_exhaustive(strukt, self.module) {
            self.error(
                self.range(callee),
                "cannot use non-exhaustive struct constructor outside its defining crate",
            );
        }
        if def.kind != StructKind::Tuple {
            let message = match def.enum_name {
                Some(_) => format!("expected function, found enum variant `{}`", def.path()),
                None => format!("expected function, found struct `{}`", def.name),
            };
            self.error(self.range(callee), message);
            self.infer_args(args);
            return Ty::ERROR;
        }
        let ty = target.unwrap_or_else(|| {
            self.instantiate_struct((strukt, variant), Some(callee), self.range(callee))
        });
        let declared =
            flux_solve::substituted_variant_fields(self.sigs, ty, variant).unwrap_or(&[]);
        self.meet_expectation(call, ty, declared);
        let fields = self.variant_fields_of(ty, variant, self.range(callee));
        let what = if def.enum_name.is_some() {
            "enum variant"
        } else {
            "struct"
        };
        self.check_arity(self.range(callee), what, (fields.len(), args.len()), false);
        for closures in [false, true] {
            for (i, &arg) in args.iter().enumerate() {
                if self.is_closure(arg) != closures {
                    continue;
                }
                if let Some(&field) = fields.get(i) {
                    if closures {
                        self.hint_constructor_closure(ty, field, arg, self.range(callee));
                    }
                    self.expect(arg, field);
                }
                let actual = self.infer_expr(arg);
                if let Some(&field) = fields.get(i) {
                    self.coerce_field(actual, field, arg, strukt, variant, i);
                }
            }
        }
        // As rustc, at the argument, then the whole call.
        let values: Vec<Option<ExprId>> = args.iter().map(|&a| Some(a)).collect();
        let values = self.variant_values(strukt, variant, values);
        self.register_struct_bounds(ty, &values, self.range(callee));
        self.register_wf(ty, self.range(call), false);
        ty
    }

    /// Relates pointees and records the reborrow for a reference-to-pointer cast.
    fn infer_reference_to_raw_cast(&mut self, operand: ExprId, from: Ty, to: Ty, fallback: bool) {
        let (TyKind::Ref(from_mutability, pointee), TyKind::RawPtr(to_mutability, target)) =
            (self.shallow(from).kind(), self.shallow(to).kind())
        else {
            return;
        };
        let target = self.shallow(target);
        let pointee = self.shallow(pointee);
        // Context may want a pointer to either the array or its first element.
        if fallback
            || !matches!(target.kind(), TyKind::Infer(_))
            || !matches!(pointee.kind(), TyKind::Array(..))
        {
            if self.can_unify(pointee, target) {
                self.unify(pointee, target);
            } else if let TyKind::Array(elem, _) = pointee.kind()
                && self.can_unify(elem, target)
            {
                self.unify(elem, target);
            }
        }
        if from_mutability == Mutability::Mut {
            self.reborrows.insert(operand, to_mutability);
        }
    }

    /// `*expr` for an `expr` of type `ty`.
    fn infer_deref(&mut self, id: ExprId, ty: Ty) -> Ty {
        let mut ty = self.shallow(ty);
        if matches!(ty.kind(), TyKind::Infer(var) if self.general_var(var)) {
            // A closure pattern can fix an associated tuple before its
            // iterator bounds determine the types of the fields.
            self.select_obligations();
            ty = self.shallow(ty);
        }
        match ty.kind() {
            TyKind::Ref(_, pointee) => pointee,
            TyKind::RawPtr(_, pointee) => {
                if self.unsafe_depth == 0 {
                    self.error(
                        self.range(id),
                        "dereference of raw pointer is unsafe and requires unsafe block",
                    );
                }
                pointee
            }
            TyKind::Error => Ty::ERROR,
            TyKind::Infer(var) if self.general_var(var) => {
                let operand = match self.body.exprs[id] {
                    Expr::Unary { operand, .. } => operand,
                    _ => id,
                };
                self.annotations_needed(operand, var, self.range(id));
                Ty::ERROR
            }
            TyKind::Adt(..) if let Some(pointee) = flux_solve::box_pointee(self.shallow(ty)) => {
                pointee
            }
            _ => {
                // `*Deref::deref(&v)`.
                let range = self.range(id);
                let shallow = self.shallow(ty);
                if let Some((target, true)) = self.deref_step(shallow, range) {
                    let step = OverloadedDeref {
                        step: 0,
                        mutability: Mutability::Not,
                        ty: shallow,
                        target,
                    };
                    self.record_overloaded_derefs(id, &[step]);
                    return target;
                }
                let ty = self.describe(ty);
                self.error(range, format!("type `{ty}` cannot be dereferenced"));
                Ty::ERROR
            }
        }
    }

    /// The element type the context wants of an array expression, if it
    /// wants an array, or a slice (behind the reference it is borrowed
    /// as).
    fn expected_elem(&mut self, expr: ExprId) -> Option<Ty> {
        let expected = self.expected.get(expr).copied()?;
        match self.shallow(expected).kind() {
            TyKind::Array(elem, _) | TyKind::Slice(elem) => Some(elem),
            _ => None,
        }
    }

    fn array_reference_target(&mut self, values: &[(ExprId, Ty)]) -> Option<Ty> {
        let mut target = values.first()?.1;
        if !matches!(self.shallow(target).kind(), TyKind::Ref(..)) {
            return None;
        }
        let mut changed = false;
        for (index, &(expr, ty)) in values.iter().enumerate().skip(1) {
            if self.shallow(ty) == self.shallow(target) || self.can_coerce(ty, target, expr) {
                continue;
            }
            // A later reference can become the target if every earlier
            // element coerces to it. An incompatible element ends the search.
            if !matches!(self.shallow(ty).kind(), TyKind::Ref(..))
                || !values[..index]
                    .iter()
                    .all(|&(earlier, actual)| self.can_coerce(actual, ty, earlier))
            {
                return None;
            }
            target = ty;
            changed = true;
        }
        changed.then_some(target)
    }

    /// `base[index]`: an element of an array or slice, which `base` may
    /// be behind references, at a `usize` index.
    /// `base[index]`: built in for arrays and slices indexed by a
    /// `usize`, otherwise `*Index::index(&base, index)`, found as rustc's
    /// `lookup_indexing` finds it: on each type `base` dereferences to,
    /// then on the slice an array unsizes to. Which of `index` and
    /// `index_mut` is called is settled once it is known whether the
    /// place is used mutably ([`Self::mutable_place`]).
    fn infer_index(&mut self, id: ExprId, base: ExprId, index: ExprId) -> Ty {
        let ty = self.infer_expr(base);
        let index_ty = self.infer_expr(index);
        // rustc points at `[index]`.
        let brackets = TextRange::new(self.range(base).end(), self.range(id).end());
        let usize = Ty::int(IntTy::Usize);
        let index_ty = self.shallow(index_ty);
        let integral = match index_ty.kind() {
            TyKind::Infer(var) => self.unknown(var).0,
            TyKind::Error | TyKind::Never => true,
            _ => index_ty == usize,
        };
        let mut step = self.shallow(ty);
        let mut derefs = 0;
        let mut steps: Vec<OverloadedDeref> = Vec::new();
        // The first type with an `Index` impl, for another index type.
        let mut indexed = None;
        let base_range = self.range(base);
        loop {
            if derefs == 128 {
                self.error(
                    base_range,
                    format!("reached the recursion limit while auto-dereferencing `{step}`"),
                );
                return Ty::ERROR;
            }
            match step.kind() {
                TyKind::Array(elem, _) | TyKind::Slice(elem) if integral => {
                    if derefs > 0 {
                        self.field_derefs.insert(id, derefs);
                    }
                    self.record_overloaded_derefs(id, &steps);
                    self.unify(index_ty, usize);
                    return elem;
                }
                TyKind::Error => return Ty::ERROR,
                TyKind::Infer(var) if self.general_var(var) => {
                    self.annotations_needed(base, var, self.range(base));
                    return Ty::ERROR;
                }
                _ => {}
            }
            if let Some(output) = self.index_overload(id, step, index_ty, derefs, false) {
                if matches!(index_ty.kind(), TyKind::Ref(Mutability::Mut, _)) {
                    self.coerce(index_ty, index_ty, index);
                }
                self.record_overloaded_derefs(id, &steps);
                return output;
            }
            // Index arguments are coercion sites. Prefer an exact mutable
            // reference impl, then try the ordinary shared reborrow.
            if let TyKind::Ref(Mutability::Mut, pointee) = index_ty.kind() {
                let shared = Ty::new(TyKind::Ref(Mutability::Not, pointee));
                if let Some(output) = self.index_overload(id, step, shared, derefs, false) {
                    self.coerce(index_ty, shared, index);
                    self.record_overloaded_derefs(id, &steps);
                    return output;
                }
            }
            // Otherwise the key coerces to the index type of the one impl
            // there is. If that is any reference, as `&Q` is, coercion
            // unifies it with the key without dereferencing.
            let key = self.only_index_type(step);
            if key.is_some() {
                indexed.get_or_insert(step);
            }
            if let TyKind::Ref(_, mut pointee) = index_ty.kind()
                && key == Some(true)
            {
                let range = self.range(index);
                for _ in 0..128 {
                    let Some((next, _)) = self.deref_step(pointee, range) else {
                        break;
                    };
                    pointee = next;
                    let shared = Ty::new(TyKind::Ref(Mutability::Not, pointee));
                    if let Some(output) = self.index_overload(id, step, shared, derefs, false) {
                        self.coerce(index_ty, shared, index);
                        self.record_overloaded_derefs(id, &steps);
                        return output;
                    }
                }
            }
            match self.deref_step(step, base_range) {
                Some((next, overloaded)) => {
                    if overloaded {
                        steps.push(OverloadedDeref {
                            step: derefs,
                            mutability: Mutability::Not,
                            ty: step,
                            target: next,
                        });
                    }
                    step = next;
                    derefs += 1;
                }
                None => break,
            }
        }
        if let TyKind::Array(elem, _) = step.kind()
            && let Some(output) = self.index_overload(id, Ty::slice(elem), index_ty, derefs, true)
        {
            self.record_overloaded_derefs(id, &steps);
            return output;
        }
        let mut what = self.describe(index_ty);
        // rustc names by their path the ranges that `core::range` has new
        // versions of.
        if let TyKind::Adt(adt, _) = index_ty.kind()
            && self.items.lang_enums.get(&adt.name) == Some(&adt.strukt)
            && matches!(adt.name.as_str(), "Range" | "RangeFrom" | "RangeInclusive")
        {
            what = format!("std::ops::{what}");
        }
        match step.kind() {
            TyKind::Array(elem, _) | TyKind::Slice(elem) => {
                let slice = self.describe(Ty::slice(elem));
                self.error(
                    self.range(index),
                    format!("the type `{slice}` cannot be indexed by `{what}`"),
                );
                elem
            }
            // A `str` is indexed only by ranges of `usize`, as rustc's
            // `Index` impls for it say.
            TyKind::Str => {
                self.error(
                    self.range(index),
                    format!("the type `str` cannot be indexed by `{what}`"),
                );
                Ty::ERROR
            }
            _ if let Some(indexed) = indexed => {
                let indexed = self.describe(indexed);
                self.error(
                    self.range(index),
                    format!("the type `{indexed}` cannot be indexed by `{what}`"),
                );
                Ty::ERROR
            }
            _ => {
                let ty = self.describe(ty);
                self.error(
                    brackets,
                    format!("cannot index into a value of type `{ty}`"),
                );
                Ty::ERROR
            }
        }
    }

    /// Whether a reference may be dereferenced to index `ty`: only one
    /// `Index` impl is for it, whose index type is a reference to more
    /// than a type parameter. `None` if it has no impl.
    fn only_index_type(&mut self, ty: Ty) -> Option<bool> {
        let t = *self.items.lang_traits.get(&Symbol::intern("index"))?;
        let mut found = None;
        self.probe(|cx| {
            let key = cx.new_var(false, TextRange::default());
            if !cx.may_hold(ty, t, Some(&[key]), 0) {
                return false;
            }
            found = Some(false);
            true
        });
        found?;
        self.probe(|cx| {
            let key = cx.new_var(false, TextRange::default());
            let trait_ref = crate::TraitRef {
                trait_: t,
                name: cx.items.traits[t].name,
                args: Ty::list(&[key]),
            };
            // The impl's bounds may tell the key's type too: a parameter
            // `K: Borrow<Q>` only borrows as itself.
            let goal = trait_ref.with_self(ty);
            if cx.selects(goal)
                && let TyKind::Ref(_, pointee) = cx.shallow(key).kind()
                && !matches!(cx.shallow(pointee).kind(), TyKind::Infer(_))
            {
                found = Some(true);
            }
            true
        });
        found
    }

    /// `base[index]` as `*Index::index(&base, index)` on `ty`, which
    /// `base` dereferences to `derefs` times (then unsized, if
    /// `unsize`), if `ty` may implement `Index<I>`: its `Output`.
    fn index_overload(
        &mut self,
        id: ExprId,
        ty: Ty,
        index_ty: Ty,
        derefs: u32,
        unsize: bool,
    ) -> Option<Ty> {
        let items = self.items;
        let t = *items.lang_traits.get(&Symbol::intern("index"))?;
        let function = items.traits[t].function(items, Symbol::intern("index"))?;
        if !self.probe(|cx| cx.may_hold(ty, t, Some(&[index_ty]), 0)) {
            return None;
        }
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: items.traits[t].name,
            args: Ty::list(&[index_ty]),
        };
        let range = self.range(id);
        self.register(trait_ref.with_self(ty), range, solve::ObligationKind::Bound);
        self.overloads.insert(id, (function, vec![ty, index_ty]));
        if derefs > 0 {
            self.field_derefs.insert(id, derefs);
        }
        if unsize {
            self.unsized_indices.insert(id, ());
        }
        self.select_obligations();
        Some(self.output(trait_ref, ty, range))
    }

    /// A projection denotes a place if its base does, or if it dereferences a
    /// reference, smart pointer, or overloaded index result.
    fn is_place_expr(&self, expr: ExprId) -> bool {
        match self.body.exprs[expr] {
            Expr::Path(Res::Local(_) | Res::Static(_) | Res::Err) | Expr::Missing => true,
            Expr::Field { expr: base, .. } => {
                self.field_derefs.get(expr).is_some() || self.is_place_expr(base)
            }
            Expr::Index { base, .. } => {
                self.field_derefs.get(expr).is_some()
                    || self.overloads.get(expr).is_some()
                    || self.is_place_expr(base)
            }
            Expr::Unary {
                op: UnaryOp::Deref, ..
            } => true,
            _ => false,
        }
    }

    /// Explicit mutable bindings require mutable overloaded dereferences
    /// and indexing of the scrutinee, just as an explicit `&mut` does.
    fn mutable_pattern_place(&mut self, pat: PatId, expr: ExprId) {
        fn has_ref_mut(body: &flux_hir::Body, pat: PatId) -> bool {
            match &body.pats[pat] {
                Pat::Bind { binding, sub } => {
                    body.bindings[*binding].by_ref == Some(true)
                        || sub.is_some_and(|p| has_ref_mut(body, p))
                }
                other => other.children(&body.lists).any(|p| has_ref_mut(body, p)),
            }
        }
        if has_ref_mut(self.body, pat) {
            self.mutable_place(expr, false, self.range(expr));
        }
    }

    /// `expr` is a place assigned to (`assign`) or borrowed mutably, by
    /// `site`, where errors point: the
    /// overloaded indexing it goes through calls `IndexMut::index_mut`, as rustc's
    /// `convert_place_derefs_to_mutable` decides once it knows.
    fn mutable_place(&mut self, expr: ExprId, assign: bool, site: TextRange) {
        self.mutable_place_in(expr, assign, site, false);
    }

    /// [`Self::mutable_place`], where `past_deref` says the place is
    /// already behind a reference: its overloaded dereferences and
    /// indexing become `DerefMut`'s and `IndexMut`'s, all of them, as
    /// rustc's do, but there the borrow checker reports a type without
    /// `IndexMut`.
    fn mutable_place_in(&mut self, expr: ExprId, assign: bool, site: TextRange, past_deref: bool) {
        let items = self.items;
        let indexing = |name| {
            let trait_ = *items.lang_traits.get(&Symbol::intern(name))?;
            let function = items.traits[trait_].function(items, Symbol::intern(name))?;
            Some((trait_, function))
        };
        let mut place = expr;
        let mut past_deref = past_deref;
        loop {
            // A call produces a fresh value. Its dereference adjustments
            // belong to its callee/receiver, not to the returned temporary
            // that is being borrowed mutably here (`v.iter().any(f)`).
            if matches!(
                self.body.exprs[place],
                Expr::Call { .. } | Expr::MethodCall { .. }
            ) {
                return;
            }
            self.make_derefs_mutable(place, site);
            // Past a dereference of a reference, rather than of a
            // `Deref` type's, what is behind it is the borrow checker's.
            let overloaded = self
                .overloaded_derefs
                .get(place)
                .map_or(0, |s| s.len() as u32);
            let base = match self.body.exprs[place] {
                Expr::Field { expr, .. } | Expr::Index { base: expr, .. } => Some(expr),
                _ => None,
            };
            let derefs = self.field_derefs.get(place).copied().unwrap_or(0);
            let through_ref = base.is_some_and(|b| self.derefs_through_ref(place, b, derefs));
            match self.body.exprs[place] {
                Expr::Field { expr: inner, .. } => {
                    past_deref |= through_ref;
                    place = inner;
                }
                Expr::Unary {
                    op: UnaryOp::Deref,
                    operand,
                } => {
                    // A `Box`'s contents are owned, as a field is.
                    past_deref |= overloaded == 0 && self.derefs_through_ref(place, operand, 1);
                    place = operand;
                }
                Expr::Index { base, .. } => {
                    if let Some((function, args)) = self.overloads.get(place).cloned()
                        && indexing("index").is_some_and(|(_, index)| index == function)
                        && let Some((index_mut, index_mut_fn)) = indexing("index_mut")
                    {
                        let (ty, index_ty) = (args[0], args[1]);
                        let range = site;
                        let known = !self.has_unknown(ty) && !self.has_unknown(index_ty);
                        if (known || past_deref)
                            && !self.probe(|cx| cx.may_hold(ty, index_mut, Some(&[index_ty]), 0))
                        {
                            // Behind a reference, it stays `Index::index`,
                            // which the borrow checker checks.
                            if past_deref {
                                place = base;
                                continue;
                            }
                            let what = self.describe(ty);
                            let message = if assign {
                                format!("cannot assign to data in an index of `{what}`")
                            } else {
                                format!("cannot borrow data in an index of `{what}` as mutable")
                            };
                            self.error(range, message);
                        } else {
                            let trait_ref = crate::TraitRef {
                                trait_: index_mut,
                                name: items.traits[index_mut].name,
                                args: Ty::list(&[index_ty]),
                            };
                            self.register(
                                trait_ref.with_self(ty),
                                range,
                                solve::ObligationKind::Bound,
                            );
                        }
                        self.overloads.insert(place, (index_mut_fn, args));
                    }
                    past_deref |= through_ref;
                    place = base;
                }
                _ => return,
            }
        }
    }

    /// `core::ops::Deref`, or `DerefMut` if `mutable`.
    fn deref_trait(&self, mutable: bool) -> Option<flux_hir::TraitId> {
        let name = if mutable { "deref_mut" } else { "deref" };
        self.items.lang_traits.get(&Symbol::intern(name)).copied()
    }

    /// One step of rustc's autoderef from `ty`: through a reference,
    /// or, for a type that may implement `Deref`, to its `Target`
    /// (`true`). Raw pointers are not dereferenced implicitly, and an
    /// unknown type stops it.
    fn deref_step(&mut self, ty: Ty, range: TextRange) -> Option<(Ty, bool)> {
        let ty = self.shallow(ty);
        // A `Box`'s contents, built in as rustc's are.
        if let Some(pointee) = flux_solve::box_pointee(ty) {
            return Some((self.shallow(pointee), false));
        }
        match ty.kind() {
            TyKind::Ref(_, pointee) => Some((self.shallow(pointee), false)),
            TyKind::Adt(..)
            | TyKind::Param(_)
            | TyKind::Alias(_)
            | TyKind::Opaque(_)
            | TyKind::Dynamic(_) => {
                let t = self.deref_trait(false)?;
                if !self.probe(|cx| cx.may_hold(ty, t, Some(&[]), 0)) {
                    return None;
                }
                let target = self.deref_target(ty, range);
                let target = self.shallow(target);
                // A `Target` of itself would dereference without end.
                (target != ty).then_some((target, true))
            }
            _ => None,
        }
    }

    /// `<ty as Deref>::Target`, normalized.
    fn deref_target(&mut self, ty: Ty, range: TextRange) -> Ty {
        let Some(t) = self.deref_trait(false) else {
            return Ty::ERROR;
        };
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: Ty::list(&[]),
        };
        let alias =
            flux_solve::traits::alias_of(self.items, trait_ref, ty, Symbol::intern("Target"));
        self.normalize(Ty::alias(alias), range)
    }

    /// Records the overloaded dereferences `steps` of `expr`, and the
    /// obligations they need: `Deref` (or `DerefMut`) of each type.
    fn record_overloaded_derefs(&mut self, expr: ExprId, steps: &[OverloadedDeref]) {
        if steps.is_empty() {
            return;
        }
        let range = self.range(expr);
        for step in steps {
            self.register_deref(step.ty, step.mutability, range);
        }
        self.overloaded_derefs.insert(expr, steps.to_vec());
    }

    fn register_deref(&mut self, ty: Ty, mutability: Mutability, range: TextRange) {
        let Some(t) = self.deref_trait(mutability == Mutability::Mut) else {
            return;
        };
        let trait_ref = crate::TraitRef {
            trait_: t,
            name: self.items.traits[t].name,
            args: Ty::list(&[]),
        };
        self.register(trait_ref.with_self(ty), range, solve::ObligationKind::Bound);
    }

    /// The overloaded dereferences of `expr` made
    /// `DerefMut::deref_mut`, as rustc's
    /// `convert_place_derefs_to_mutable` does for a place used mutably,
    /// where its type implements `DerefMut`.
    fn make_derefs_mutable(&mut self, expr: ExprId, site: TextRange) {
        let Some(mut steps) = self.overloaded_derefs.get(expr).cloned() else {
            return;
        };
        let Some(deref_mut) = self.deref_trait(true) else {
            return;
        };
        for step in steps.iter_mut() {
            // Without `DerefMut`, it stays `Deref::deref`, which the
            // borrow checker finds written through (E0594, E0596).
            let known = !self.has_unknown(step.ty);
            if step.mutability == Mutability::Mut
                || known && !self.probe(|cx| cx.may_hold(step.ty, deref_mut, Some(&[]), 0))
            {
                continue;
            }
            self.register_deref(step.ty, Mutability::Mut, site);
            step.mutability = Mutability::Mut;
        }
        self.overloaded_derefs.insert(expr, steps);
    }

    /// Whether `derefs` of `expr`'s dereferences of `base` go through a
    /// reference or raw pointer, rather than only `Box`es and `Deref`
    /// types.
    fn derefs_through_ref(&mut self, expr: ExprId, base: ExprId, derefs: u32) -> bool {
        let Some(&ty) = self.expr_types.get(base) else {
            return false;
        };
        let steps = self
            .overloaded_derefs
            .get(expr)
            .cloned()
            .unwrap_or_default();
        let mut ty = self.shallow(ty);
        for step in 0..derefs {
            if let Some(o) = steps.iter().find(|o| o.step == step) {
                ty = self.shallow(o.target);
                continue;
            }
            if let Some(pointee) = flux_solve::box_pointee(ty) {
                ty = self.shallow(pointee);
                continue;
            }
            return true;
        }
        false
    }

    /// `ty` with references removed, and how many there were.
    fn autoderef(&mut self, ty: Ty) -> (Ty, u32) {
        let mut ty = self.shallow(ty);
        let mut derefs = 0;
        while let TyKind::Ref(_, pointee) = ty.kind() {
            ty = self.shallow(pointee);
            derefs += 1;
        }
        (ty, derefs)
    }

    fn infer_field(&mut self, id: ExprId, base: ExprId, name: Symbol) -> Ty {
        let ty = self.infer_expr(base);
        let (items, sigs) = (self.items, self.sigs);
        let range = self
            .source_map
            .expr_fields
            .get(id)
            .and_then(|names| names.first())
            .copied()
            .unwrap_or_else(|| self.range(id));
        // Each type the base dereferences to, as rustc's `check_field`
        // goes: the first with an accessible field of this name, else
        // the first with a private one.
        let mut base_ty = self.shallow(ty);
        if matches!(base_ty.kind(), TyKind::Infer(var) if self.general_var(var))
            && tuple_index(name).is_some()
        {
            // A closure pattern can expose a receiver's tuple shape after
            // its iterator and associated type obligations were registered.
            self.select_obligations();
            base_ty = self.shallow(ty);
        }
        let mut derefs = 0;
        let mut steps: Vec<OverloadedDeref> = Vec::new();
        let mut private = None;
        loop {
            if derefs == 128 {
                self.error(
                    range,
                    format!("reached the recursion limit while auto-dereferencing `{base_ty}`"),
                );
                return Ty::ERROR;
            }
            let field = match base_ty.kind() {
                TyKind::Tuple(elements) => tuple_index(name)
                    .filter(|&i| i < elements.len())
                    .map(|_| true),
                TyKind::Adt(adt, _) => {
                    let def = &items.structs[adt.strukt];
                    def.field(name)
                        .map(|(i, _)| items.is_visible(def.fields[i].vis, self.module))
                }
                _ => None,
            };
            match field {
                Some(true) => {
                    private = None;
                    break;
                }
                Some(false) if private.is_none() => {
                    private = Some((base_ty, derefs, steps.len()));
                }
                _ => {}
            }
            match self.deref_step(base_ty, range) {
                Some((next, overloaded)) => {
                    if overloaded {
                        steps.push(OverloadedDeref {
                            step: derefs,
                            mutability: Mutability::Not,
                            ty: base_ty,
                            target: next,
                        });
                    }
                    base_ty = next;
                    derefs += 1;
                }
                None => break,
            }
        }
        if let Some((ty, d, len)) = private {
            (base_ty, derefs) = (ty, d);
            steps.truncate(len);
        }
        if derefs > 0 {
            self.field_derefs.insert(id, derefs);
        }
        self.record_overloaded_derefs(id, &steps);
        let found = match base_ty.kind() {
            TyKind::Tuple(elements) => tuple_index(name).and_then(|i| Some((i, *elements.get(i)?))),
            TyKind::Adt(adt, args) => items.structs[adt.strukt]
                .field(name)
                // Keep the declared projection until the caller's bounds
                // can decide it. Layout's field query may select a merely
                // possible impl without that environment.
                .map(|(i, _)| (i, sigs.structs[adt.strukt][i].subst(args)))
                .map(|(i, ty)| (i, self.normalize(ty, range))),
            TyKind::Error => return Ty::ERROR,
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool => {
                self.error(
                    range,
                    format!("`{base_ty}` is a primitive type and therefore doesn't have fields"),
                );
                return Ty::ERROR;
            }
            TyKind::Infer(var) if self.unknown(var).0 => {
                self.error(
                    range,
                    "`{integer}` is a primitive type and therefore doesn't have fields",
                );
                return Ty::ERROR;
            }
            TyKind::Infer(var) if self.float_var(var) => {
                self.error(
                    range,
                    "`{float}` is a primitive type and therefore doesn't have fields",
                );
                return Ty::ERROR;
            }
            TyKind::Infer(var) => {
                self.annotations_needed(base, var, self.range(base));
                return Ty::ERROR;
            }
            _ => None,
        };
        match found {
            Some((index, ty)) => {
                self.field_indices.insert(id, index as u32);
                if let TyKind::Adt(adt, _) = base_ty.kind() {
                    let def = &items.structs[adt.strukt];
                    if def.is_union && self.unsafe_depth == 0 && self.union_write != Some(id) {
                        self.error(
                            range,
                            "access to union field is unsafe and requires unsafe function or block",
                        );
                    }
                    if !items.is_visible(def.fields[index].vis, self.module) {
                        self.error(
                            range,
                            format!("field `{name}` of struct `{}` is private", def.name),
                        );
                    }
                }
                ty
            }
            None => {
                // rustc names the type before dereferencing: `&S`.
                let is_method = match base_ty.kind() {
                    TyKind::Adt(adt, _) => items
                        .assoc_function(flux_hir::ImplTarget::Struct(adt.strukt), name)
                        .is_some_and(|f| items.functions[f].has_self),
                    _ => false,
                };
                let ty = self.describe(ty);
                let message = if is_method {
                    format!("attempted to take value of method `{name}` on type `{ty}`")
                } else {
                    format!("no field `{name}` on type `{ty}`")
                };
                self.error(range, message);
                Ty::ERROR
            }
        }
    }

    /// `S { a: 1, b, ..base }`
    fn infer_record(
        &mut self,
        id: ExprId,
        target: RecordTarget,
        fields: &[(Symbol, ExprId)],
        spread: Option<ExprId>,
    ) -> Ty {
        let items = self.items;
        let range = self.range(id);
        let origin = self.source_map.paths.get(id).copied().unwrap_or(range);
        let (strukt, variant, ty) = match target {
            RecordTarget::Nominal(strukt, variant) => (
                strukt,
                variant,
                self.instantiate_struct((strukt, variant), Some(id), origin),
            ),
            RecordTarget::Associated(written) => {
                let ty = self.resolve_body_type_with(written, false, true, true);
                match ty.kind() {
                    TyKind::Adt(adt, _) if !items.structs[adt.strukt].is_enum() => {
                        (adt.strukt, 0, ty)
                    }
                    _ => {
                        if !ty.has_error() {
                            self.error(
                                origin,
                                format!("expected struct or union type, found `{ty}`"),
                            );
                        }
                        for expr in fields.iter().map(|&(_, expr)| expr).chain(spread) {
                            self.infer_expr(expr);
                        }
                        return Ty::ERROR;
                    }
                }
            }
        };
        let def = items.structs[strukt].variant(variant);
        let union = items.structs[strukt].is_union;
        if items.externally_non_exhaustive_variant(strukt, variant, self.module) {
            self.error(
                range,
                "cannot create non-exhaustive variant using struct expression",
            );
        }
        if !items.structs[strukt].is_enum() && items.externally_non_exhaustive(strukt, self.module)
        {
            self.error(
                range,
                "cannot create non-exhaustive struct using struct expression",
            );
        }
        if union && (fields.len() != 1 || spread.is_some()) {
            self.error(range, "union expressions must have exactly one field");
        }
        self.meet_expectation(id, ty, &[]);
        let field_types = self.variant_fields_of(ty, variant, range);
        let names = self.source_map.expr_fields.get(id);
        let mut seen = Vec::new();
        let mut unknown = false;
        let mut private = Vec::new();
        for (i, &(name, value)) in fields.iter().enumerate() {
            if let Some((index, _)) = def.field(name)
                && let Some(&field_ty) = field_types.get(index)
            {
                if self.is_closure(value)
                    && let TyKind::Adt(_, args) = ty.kind()
                {
                    let predicates = self
                        .sigs
                        .struct_predicates
                        .get(strukt)
                        .map_or(&[][..], |p| &**p);
                    let projections = self
                        .sigs
                        .struct_projections
                        .get(strukt)
                        .map_or(&[][..], |p| &**p);
                    if let Some(hint) =
                        self.closure_hint_from(predicates, projections, args, field_ty)
                    {
                        self.closure_hints.insert(self.blame(value), hint);
                    }
                }
                self.expect(value, field_ty);
            }
            let value_ty = self.infer_expr(value);
            let name_range = names.and_then(|n| n.get(i)).copied().unwrap_or(range);
            if let Some((_, field)) = def.field(name)
                && !items.is_visible(field.vis, self.module)
                && !seen.contains(&name)
            {
                private.push((name, name_range));
            }
            if seen.contains(&name) {
                self.error(
                    name_range,
                    format!("field `{name}` specified more than once"),
                );
                continue;
            }
            seen.push(name);
            match def.field(name) {
                Some((index, _)) => {
                    // No types when the struct's own type is in error.
                    if let Some(&field_ty) = field_types.get(index) {
                        self.coerce_field(value_ty, field_ty, value, strukt, variant, index);
                    }
                }
                None => {
                    unknown = true;
                    self.error(
                        name_range,
                        format!(
                            "{} `{}` has no field named `{name}`",
                            def.what(),
                            def.path()
                        ),
                    );
                }
            }
        }
        match spread {
            Some(base) if def.enum_name.is_some() => {
                self.infer_expr(base);
                self.error(
                    self.range(base),
                    "functional record update syntax requires a struct",
                );
            }
            Some(base) => {
                let base_ty = self.infer_expr(base);
                self.coerce(base_ty, ty, base);
                // The fields taken from `base` must be visible too.
                let base_range = self.range(base);
                for field in def.fields.iter() {
                    if !seen.contains(&field.name) && !items.is_visible(field.vis, self.module) {
                        private.push((field.name, base_range));
                    }
                }
            }
            None => {
                let missing: Vec<Symbol> = def
                    .fields
                    .iter()
                    .map(|f| f.name)
                    .filter(|name| !seen.contains(name))
                    .collect();
                // rustc reports unknown fields instead of missing ones.
                if !union && !missing.is_empty() && !unknown {
                    let message = format!(
                        "missing {} in initializer of `{}`",
                        list_fields(&missing),
                        items.structs[strukt].name
                    );
                    let path = self.source_map.paths.get(id).copied();
                    self.error(path.unwrap_or(range), message);
                }
            }
        }
        self.private_fields(def.name, &private);
        let values: Vec<Option<ExprId>> = def
            .fields
            .iter()
            .map(|f| {
                fields
                    .iter()
                    .find(|(name, _)| *name == f.name)
                    .map(|&(_, v)| v)
            })
            .collect();
        let values = self.variant_values(strukt, variant, values);
        self.register_struct_bounds(ty, &values, origin);
        ty
    }
}

/// Whether the receiver wraps its impl or trait's Self in pointers other
/// than one reference.
fn wrapped_self(items: &ItemTree, sigs: &Signatures, f: FunctionId) -> bool {
    receiver_shape(items, sigs, f).is_some_and(|shape| flux_solve::is_wrapped_receiver(&shape))
}

/// The pointers method `f`'s receiver wraps its `Self` in.
fn receiver_shape(
    items: &ItemTree,
    sigs: &Signatures,
    f: FunctionId,
) -> Option<Vec<flux_solve::ReceiverWrap>> {
    let self_ty = match items.functions[f].owner {
        Some(flux_hir::Owner::Impl(imp)) => sigs.impls.get(imp).copied(),
        Some(flux_hir::Owner::Trait(_)) => Some(Ty::param(0, flux_intern::kw::SelfUpper)),
        None => None,
    }?;
    let receiver = *sigs.fns.get(f)?.params.first()?;
    flux_solve::receiver_shape(items, receiver, self_ty)
}

/// How method `f` takes `self`: by value (`None`) or by reference.
fn self_mode(sigs: &Signatures, f: FunctionId) -> Option<Mutability> {
    match sigs
        .fns
        .get(f)
        .and_then(|sig| sig.params.first())
        .map(|ty| ty.kind())
    {
        Some(TyKind::Ref(mutable, _)) => Some(mutable),
        _ => None,
    }
}

/// What messages call `function`.
fn function_kind(function: &flux_hir::Function) -> &'static str {
    match function.owner {
        _ if function.has_self => "method",
        Some(_) => "associated function",
        None => "function",
    }
}

/// The element `name`, as in `t.0`, names in a tuple.
fn tuple_index(name: Symbol) -> Option<usize> {
    let name = name.as_str();
    name.parse().ok().filter(|i: &usize| i.to_string() == name)
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The elements of a tuple type.
fn tuple_elements(ty: Ty) -> &'static [Ty] {
    match ty.kind() {
        TyKind::Tuple(elements) => elements,
        _ => &[],
    }
}

/// Field names as rustc lists them: "field `a`", "fields `a` and `b`",
/// "fields `a`, `b` and `c`", "fields `a`, `b`, `c` and 2 other fields".
fn list_fields(names: &[Symbol]) -> String {
    let quoted: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    match quoted.as_slice() {
        [only] => format!("field {only}"),
        [init @ .., last] if quoted.len() <= 3 => format!("fields {} and {last}", init.join(", ")),
        _ => {
            let others = quoted.len() - 3;
            format!(
                "fields {} and {others} other field{}",
                quoted[..3].join(", "),
                plural(others)
            )
        }
    }
}

/// The `lang` name of the trait for `op` on types other than integers
/// and `bool`, and its method's name; `None` if flux has none.
fn lang_method(op: BinaryOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinaryOp::Arith(arith) | BinaryOp::Assign(Some(arith)) => {
            let names = match arith {
                ArithOp::Add => ("add", "add_assign"),
                ArithOp::Sub => ("sub", "sub_assign"),
                ArithOp::Mul => ("mul", "mul_assign"),
                ArithOp::Div => ("div", "div_assign"),
                ArithOp::Rem => ("rem", "rem_assign"),
                ArithOp::BitAnd => ("bitand", "bitand_assign"),
                ArithOp::BitOr => ("bitor", "bitor_assign"),
                ArithOp::BitXor => ("bitxor", "bitxor_assign"),
                ArithOp::Shl => ("shl", "shl_assign"),
                ArithOp::Shr => ("shr", "shr_assign"),
            };
            if matches!(op, BinaryOp::Assign(_)) {
                (names.1, names.1)
            } else {
                (names.0, names.0)
            }
        }
        BinaryOp::Cmp(CmpOp::Eq) => ("eq", "eq"),
        BinaryOp::Cmp(CmpOp::Ne) => ("eq", "ne"),
        BinaryOp::Cmp(CmpOp::Lt) => ("partial_ord", "lt"),
        BinaryOp::Cmp(CmpOp::Le) => ("partial_ord", "le"),
        BinaryOp::Cmp(CmpOp::Gt) => ("partial_ord", "gt"),
        BinaryOp::Cmp(CmpOp::Ge) => ("partial_ord", "ge"),
        BinaryOp::Logic(_) | BinaryOp::Assign(None) => return None,
    })
}

/// rustc's message for an operator its operand types do not support.
fn binary_error(op: BinaryOp, lhs: &dyn std::fmt::Display, rhs: &dyn std::fmt::Display) -> String {
    let op_str = op_text(op);
    match op {
        BinaryOp::Arith(ArithOp::Add) => format!("cannot add `{rhs}` to `{lhs}`"),
        BinaryOp::Arith(ArithOp::Sub) => format!("cannot subtract `{rhs}` from `{lhs}`"),
        BinaryOp::Arith(ArithOp::Mul) => format!("cannot multiply `{lhs}` by `{rhs}`"),
        BinaryOp::Arith(ArithOp::Div) => format!("cannot divide `{lhs}` by `{rhs}`"),
        BinaryOp::Arith(ArithOp::Rem) => {
            format!("cannot calculate the remainder of `{lhs}` divided by `{rhs}`")
        }
        BinaryOp::Arith(_) => format!("no implementation for `{lhs} {op_str} {rhs}`"),
        BinaryOp::Assign(_) => {
            format!("binary assignment operation `{op_str}` cannot be applied to type `{lhs}`")
        }
        BinaryOp::Cmp(_) | BinaryOp::Logic(_) => {
            format!("binary operation `{op_str}` cannot be applied to type `{lhs}`")
        }
    }
}

fn op_text(op: BinaryOp) -> &'static str {
    let arith = |op: ArithOp| match op {
        ArithOp::Add => "+",
        ArithOp::Sub => "-",
        ArithOp::Mul => "*",
        ArithOp::Div => "/",
        ArithOp::Rem => "%",
        ArithOp::Shl => "<<",
        ArithOp::Shr => ">>",
        ArithOp::BitXor => "^",
        ArithOp::BitOr => "|",
        ArithOp::BitAnd => "&",
    };
    match op {
        BinaryOp::Logic(LogicOp::And) => "&&",
        BinaryOp::Logic(LogicOp::Or) => "||",
        BinaryOp::Arith(op) => arith(op),
        BinaryOp::Assign(Some(op)) => match op {
            ArithOp::Add => "+=",
            ArithOp::Sub => "-=",
            ArithOp::Mul => "*=",
            ArithOp::Div => "/=",
            ArithOp::Rem => "%=",
            ArithOp::Shl => "<<=",
            ArithOp::Shr => ">>=",
            ArithOp::BitXor => "^=",
            ArithOp::BitOr => "|=",
            ArithOp::BitAnd => "&=",
        },
        BinaryOp::Assign(None) => "=",
        BinaryOp::Cmp(op) => match op {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        },
    }
}

/// For `lhs == rhs` between arrays of one length, or an array and a
/// slice or a reference to one, either way round (`[A; N] == [B]`,
/// `&[A] == [B; N]`): the element types `A` and `B`, as `core`'s impls
/// for them have them.
fn array_eq_elems(lhs: Ty, rhs: Ty) -> Option<(Ty, Ty)> {
    let slice_behind = |t: Ty| match t.kind() {
        TyKind::Ref(_, s) => match s.kind() {
            TyKind::Slice(e) => Some(e),
            _ => None,
        },
        _ => None,
    };
    match (lhs.kind(), rhs.kind()) {
        (TyKind::Array(a, n), TyKind::Array(b, m)) if n == m => Some((a, b)),
        (TyKind::Array(a, _), TyKind::Slice(b)) | (TyKind::Slice(a), TyKind::Array(b, _)) => {
            Some((a, b))
        }
        (TyKind::Array(a, _), _) => Some((a, slice_behind(rhs)?)),
        (_, TyKind::Array(b, _)) => Some((slice_behind(lhs)?, b)),
        _ => None,
    }
}
